mod audio;
mod capture;
mod desktop;
mod eye;
mod gpu;
mod image;
mod input;
mod overlay;
mod render;
mod session;
mod uia;
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, Read, Write},
    sync::mpsc,
    thread,
};
enum Message {
    Frame,
    Closed,
    Request(u64, Value),
    Encoded,
    Input(input::Done),
}
static SHUTDOWN: std::sync::OnceLock<mpsc::Sender<Message>> = std::sync::OnceLock::new();
use windows::Win32::{
    System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED},
    UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--render") {
        return render::run(&args[1..]);
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }
    if args.first().map(String::as_str) == Some("--catalog") {
        println!(
            "{}",
            desktop::catalog(args.get(1).map(|s| s.parse()).transpose()?, None)?
        );
        return Ok(());
    }
    ensure!(
        (args.len() == 3 || (args.len() == 4 && args[3] == "--allow-audio"))
            && args[0] == "--dsh-share" && args[1] == "--isolated",
        "expected --catalog or --dsh-share --isolated --source=window:HWND:PID [--allow-audio]"
    );
    let mut token = String::new();
    io::stdin().lock().take(128).read_line(&mut token)?;
    let (tx, rx) = mpsc::channel();
    let _ = SHUTDOWN.set(tx.clone());
    let allow_audio = args.len() == 4;
    let mut session = match session::Session::open(&args[2], token.trim(), tx.clone(), &rx, allow_audio) {
        Ok(session) => session,
        Err(e) => {
            println!("ERROR {}", e.to_string().replace(['\r', '\n'], " "));
            return Err(e);
        }
    };
    println!("READY {}", session.eye.session);
    io::stdout().flush()?;
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut buf = Vec::new();
            if !matches!(input.read_until(b'\n', &mut buf), Ok(1..)) {
                break;
            }
            let Ok(mut envelope) = serde_json::from_slice::<Value>(&buf) else {
                break;
            };
            let Some(id) = envelope["id"].as_u64() else {
                break;
            };
            if !envelope["params"].is_object()
                || tx
                    .send(Message::Request(id, envelope["params"].take()))
                    .is_err()
            {
                break;
            }
        }
        let _ = tx.send(Message::Closed);
    });
    session.serve(rx)
}

fn uid() -> String {
    format!(
        "{:?}",
        unsafe { windows::Win32::System::Com::CoCreateGuid() }.unwrap()
    )
}

fn reply(id: u64, result: Result<Value>) {
    write_reply(id, result, &[])
}
fn write_reply(id: u64, result: Result<Value>, bytes: &[u8]) {
    let header = match result {
        Ok(result) => json!({"id":id,"ok":true,"result":result}),
        Err(e) => json!({"id":id,"ok":false,"error":e.to_string()}),
    };
    let mut out = io::stdout().lock();
    if writeln!(out, "{header}")
        .and_then(|_| out.write_all(bytes))
        .and_then(|_| out.flush())
        .is_err()
    {
        // Let the session unwind and release held inputs even if the client
        // disappeared while a response was in flight.
        if let Some(tx) = SHUTDOWN.get() {
            let _ = tx.send(Message::Closed);
        }
    }
}
