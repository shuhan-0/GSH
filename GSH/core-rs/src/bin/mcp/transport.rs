//! Keep the host's stdio handles alive across Windows executable replacement.
//! Only the worker owns a window session. Never retry a possibly delivered call.
use gsh_core::job::JobGroup;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
};

fn version(path: &Path) -> io::Result<(u64, u64, u64)> {
    let m = fs::metadata(path)?;
    Ok((m.creation_time(), m.last_write_time(), m.file_size()))
}

#[derive(Default)]
struct Session {
    pending: Vec<Value>,
    connected: bool,
    closed: bool,
}

fn failed(id: &Value) {
    let error = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,
        "message":"GSH worker unavailable. Session lost. Check the target before repeating input."}});
    let _ = writeln!(io::stdout().lock(), "{error}");
}

struct Worker {
    child: Child,
    session: Arc<Mutex<Session>>,
    reader: thread::JoinHandle<()>,
    version: (u64, u64, u64),
}

impl Worker {
    fn start(path: &Path, args: &[String], job: &JobGroup) -> io::Result<Self> {
        let version = version(path)?;
        let mut child = Command::new(path)
            .arg("--stdio-worker")
            .args(args)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        job.assign(&child);
        let pipe = child.stdout.take().unwrap();
        let session = Arc::new(Mutex::new(Session::default()));
        let state = session.clone();
        let reader = thread::spawn(move || {
            let mut input = BufReader::new(pipe);
            let mut line = String::new();
            loop {
                line.clear();
                if !matches!(input.read_line(&mut line), Ok(n) if n > 0) {
                    break;
                }
                // Live frames have no id. Forward them without decoding the PNG.
                if !line.starts_with("{\"jsonrpc\":\"2.0\",\"method\":") {
                    if let Ok(reply) = serde_json::from_str::<Value>(&line) {
                        let mut s = state.lock().unwrap();
                        if let Some(id) = reply.get("id") {
                            if let Some(i) = s.pending.iter().position(|x| x == id) {
                                s.pending.swap_remove(i);
                            }
                        }
                        if let Some(v) = reply["result"]["_meta"]["gsh/connected"].as_bool() {
                            s.connected = v;
                        }
                    }
                }
                let mut out = io::stdout().lock();
                if out
                    .write_all(line.as_bytes())
                    .and_then(|_| out.flush())
                    .is_err()
                {
                    break;
                }
            }
            let mut s = state.lock().unwrap();
            s.closed = true;
            for id in s.pending.drain(..) {
                failed(&id);
            }
        });
        Ok(Self {
            child,
            session,
            reader,
            version,
        })
    }

    fn stop(mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
        let _ = self.reader.join();
    }
}

pub fn serve(args: &[String]) -> io::Result<()> {
    // Capture the original installation path before publication renames it.
    let path = env::current_exe()?;
    let job = JobGroup::new()?;
    let mut worker = Worker::start(&path, args, &job)?;
    for line in io::stdin().lock().lines() {
        let line = line?;
        let id = serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|req| req.get("id").cloned());
        let (closed, idle) = {
            let s = worker.session.lock().unwrap();
            (s.closed, !s.connected && s.pending.is_empty())
        };
        if closed || (idle && version(&path).is_ok_and(|v| v != worker.version)) {
            match Worker::start(&path, args, &job) {
                Ok(next) => {
                    worker.stop();
                    worker = next;
                    if id.is_some() {
                        println!(
                            r#"{{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}}"#
                        );
                    }
                }
                Err(e) => eprintln!("GSH worker startup: {e}"),
            }
        }
        {
            let mut s = worker.session.lock().unwrap();
            if s.closed {
                if let Some(id) = id {
                    failed(&id);
                }
                continue;
            }
            if let Some(id) = id {
                s.pending.push(id);
            }
        }
        if writeln!(worker.child.stdin.as_mut().unwrap(), "{line}").is_err() {
            // The reader resolves all outstanding ids on EOF, exactly once.
            let _ = worker.child.kill();
        }
    }
    worker.stop();
    Ok(())
}
