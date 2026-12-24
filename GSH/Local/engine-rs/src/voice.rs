//! Local voice utilities: PCM16-to-WAV framing, optional HTTP Whisper ASR,
//! and Windows built-in offline System.Speech transcription (1:1 parity with voice.mjs).
use crate::job::{assign_opt, JobGroup};
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static VOICE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    pub backend: String,
}

/// Convert raw s16le PCM to a 44-byte RIFF/WAVE buffer (aligns odd length down to block_align).
pub fn pcm16_to_wav(pcm: &[u8], sample_rate: u32, channels: u16) -> Result<Vec<u8>, String> {
    if !(8_000..=192_000).contains(&sample_rate) {
        return Err("invalid_sample_rate".into());
    }
    if !(1..=2).contains(&channels) {
        return Err("invalid_channels".into());
    }
    let block_align = (channels as usize) * 2;
    let aligned_len = pcm.len() - (pcm.len() % block_align);
    let data = &pcm[..aligned_len];
    let byte_rate = sample_rate * (block_align as u32);
    let data_len = u32::try_from(data.len()).map_err(|_| "audio_too_large".to_string())?;
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&(block_align as u16).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(data);
    Ok(out)
}

fn unique_temp_wav() -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = VOICE_SEQ.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!("gsh-voice-{}-{ts}-{seq}.wav", std::process::id()))
}

fn cleanup_temp_file(path: &PathBuf) {
    if fs::remove_file(path).is_err() {
        thread::sleep(Duration::from_millis(180));
        let _ = fs::remove_file(path);
    }
}

fn powershell_exe() -> PathBuf {
    let root = env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    PathBuf::from(root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

fn run_ps_with_cancel(
    script: &str,
    envs: &[(&str, String)],
    cancel: &AtomicBool,
    job: Option<&JobGroup>,
) -> Result<String, String> {
    let mut cmd = Command::new(powershell_exe());
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    assign_opt(job, &child);

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = std::io::Read::read_to_end(&mut r, &mut buf);
        }
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = std::io::Read::read_to_end(&mut r, &mut buf);
        }
        buf
    });

    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("aborted".into());
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("ASR timeout".into());
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(e.to_string()),
        }
    };

    let stdout = String::from_utf8_lossy(&out_handle.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_handle.join().unwrap_or_default()).into_owned();
    if !status.success() {
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            format!("ASR failed with status {status}")
        } else {
            msg.chars().take(300).collect()
        });
    }
    Ok(stdout.trim().to_string())
}

fn transcribe_http(wav: &[u8], url: &str, cancel: &AtomicBool, job: Option<&JobGroup>) -> Result<Transcript, String> {
    let file = unique_temp_wav();
    fs::write(&file, wav).map_err(|e| e.to_string())?;
    let script = concat!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; ",
        "Add-Type -AssemblyName System.Net.Http; ",
        "$client = New-Object System.Net.Http.HttpClient; ",
        "$client.Timeout = [TimeSpan]::FromSeconds(20); ",
        "try { ",
        "  $mp = New-Object System.Net.Http.MultipartFormDataContent; ",
        "  $bytes = [IO.File]::ReadAllBytes($env:GSH_VOICE_FILE); ",
        "  $fc = New-Object System.Net.Http.ByteArrayContent(,$bytes); ",
        "  $fc.Headers.ContentType = [Net.Http.Headers.MediaTypeHeaderValue]::Parse('audio/wav'); ",
        "  $mp.Add($fc, 'file', 'voice.wav'); ",
        "  if ($env:GSH_ASR_MODEL) { $mp.Add((New-Object System.Net.Http.StringContent($env:GSH_ASR_MODEL)), 'model') }; ",
        "  $req = New-Object System.Net.Http.HttpRequestMessage([Net.Http.HttpMethod]::Post, $env:GSH_ASR_URL_TARGET); ",
        "  $req.Content = $mp; ",
        "  if ($env:GSH_ASR_KEY) { $req.Headers.Authorization = New-Object System.Net.Http.Headers.AuthenticationHeaderValue('Bearer', $env:GSH_ASR_KEY) }; ",
        "  $res = $client.SendAsync($req).GetAwaiter().GetResult(); ",
        "  if (-not $res.IsSuccessStatusCode) { throw ('ASR endpoint returned ' + [int]$res.StatusCode) }; ",
        "  $body = $res.Content.ReadAsStringAsync().GetAwaiter().GetResult(); ",
        "  $ct = if ($res.Content.Headers.ContentType) { $res.Content.Headers.ContentType.MediaType } else { '' }; ",
        "  if ($ct -like '*json*') { $obj = $body | ConvertFrom-Json; [Console]::Out.Write([string]$obj.text) } ",
        "  else { [Console]::Out.Write($body) } ",
        "} finally { $client.Dispose() }"
    );
    let res = run_ps_with_cancel(
        script,
        &[
            ("GSH_VOICE_FILE", file.to_string_lossy().into_owned()),
            ("GSH_ASR_URL_TARGET", url.to_string()),
        ],
        cancel,
        job,
    );
    cleanup_temp_file(&file);
    res.map(|text| Transcript {
        text,
        backend: "asr-http".into(),
    })
}

fn transcribe_windows_speech(
    wav: &[u8],
    cancel: &AtomicBool,
    job: Option<&JobGroup>,
) -> Result<Transcript, String> {
    if !cfg!(windows) {
        return Err("Windows speech recognizer requires Windows".into());
    }
    let file = unique_temp_wav();
    fs::write(&file, wav).map_err(|e| e.to_string())?;
    let script = concat!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; ",
        "Add-Type -AssemblyName System.Speech; ",
        "$list = [System.Speech.Recognition.SpeechRecognitionEngine]::InstalledRecognizers(); ",
        "if (-not $list -or $list.Count -eq 0) { throw 'no_windows_recognizer' }; ",
        "$ui = [Globalization.CultureInfo]::CurrentUICulture; ",
        "$cur = [Globalization.CultureInfo]::CurrentCulture; ",
        "$pick = ($list | Where-Object { $_.Culture.Name -eq $ui.Name } | Select-Object -First 1); ",
        "if (-not $pick) { $pick = ($list | Where-Object { $_.Culture.TwoLetterISOLanguageName -eq $ui.TwoLetterISOLanguageName } | Select-Object -First 1) }; ",
        "if (-not $pick) { $pick = ($list | Where-Object { $_.Culture.Name -eq $cur.Name } | Select-Object -First 1) }; ",
        "if (-not $pick) { $pick = $list[0] }; ",
        "$eng = New-Object System.Speech.Recognition.SpeechRecognitionEngine($pick.Culture); ",
        "try { ",
        "  $eng.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar)); ",
        "  $eng.SetInputToWaveFile($env:GSH_VOICE_FILE); ",
        "  $parts = New-Object System.Collections.Generic.List[string]; ",
        "  while ($true) { ",
        "    $r = $eng.Recognize(); ",
        "    if ($null -eq $r) { break }; ",
        "    if ($r.Text) { $parts.Add($r.Text) } ",
        "  }; ",
        "  [Console]::Out.Write(($parts -join ' ').Trim()) ",
        "} finally { $eng.Dispose() }"
    );
    let res = run_ps_with_cancel(
        script,
        &[("GSH_VOICE_FILE", file.to_string_lossy().into_owned())],
        cancel,
        job,
    );
    cleanup_temp_file(&file);
    res.map(|text| Transcript {
        text,
        backend: "windows-speech".into(),
    })
}

pub fn transcribe_audio(
    wav: &[u8],
    cancel: &AtomicBool,
    job: Option<&JobGroup>,
) -> Result<Transcript, String> {
    if wav.len() < 44 {
        return Err("empty_audio".into());
    }
    if let Ok(url) = env::var("GSH_ASR_URL") {
        if !url.trim().is_empty() {
            return transcribe_http(wav, url.trim(), cancel, job);
        }
    }
    transcribe_windows_speech(wav, cancel, job)
}
