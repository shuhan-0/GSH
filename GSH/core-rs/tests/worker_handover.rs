//! Run with the WindowsFixture.cs build from check.ps1. Only send directed
//! window messages to this test's nonactivating receiver, never system input.
#![cfg(windows)]
use gsh_core::{
    client::{ClientConfig, GshClient, WorkerSubmission},
    mcp::{execute_worker_tool_call, tools},
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires nonactivating WindowsFixture and native helper"]
fn transfer_during_drag_and_steer_during_chord() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../build")
        .canonicalize()
        .unwrap();
    let mut receiver = Command::new(dir.join("windows-receiver.exe"))
        .creation_flags(0x08000000)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(receiver.stdout.take().unwrap()).lines();
    let window = output.next().unwrap().unwrap().parse::<u64>().unwrap();
    let mut input = receiver.stdin.take().unwrap();
    let mut tell = |line: &str| {
        writeln!(input, "{line}").unwrap();
        output.next().unwrap().unwrap()
    };
    let steer = Arc::new(AtomicBool::new(false));
    let client = Arc::new(
        GshClient::new(ClientConfig {
            helper_home: Some(dir.join("windows")),
            action_animations: false,
            ..Default::default()
        })
        .with_steering(steer.clone()),
    );
    let cancel = AtomicBool::new(false);
    let connection = client
        .call(
            "vision",
            json!({"action":"connect","pid":receiver.id(),"window":window}),
            &cancel,
        )
        .unwrap();
    assert_eq!(connection.data["connected"], true, "{}", connection.data);
    let tools = tools(false, false, true);
    let send = |ticket: &WorkerSubmission, actions: Value| {
        execute_worker_tool_call(
            &client,
            &tools,
            "screen",
            json!({"via":"window","actions":actions}),
            &cancel,
            Some(ticket),
        )
        .0
        .data
    };
    let mut worker = client.start_worker(1).unwrap();
    let first = worker.proposal(None);
    let delayed = worker.proposal(None);
    assert_eq!(tell("trace"), "ready");
    let mut wait_event = |msg: u64| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let trace: Vec<Value> = serde_json::from_str(&tell("events")).unwrap();
            if trace.iter().any(|e| e[0] == msg) {
                return trace;
            }
            assert!(Instant::now() < deadline, "missing event {msg}: {trace:?}");
            thread::sleep(Duration::from_millis(10));
        }
    };
    thread::scope(|scope| {
        let old = scope.spawn(|| {
            send(
                &first,
                json!([
                    {"op":"move","x":70,"y":120},{"op":"down"},{"op":"wait","ms":3500},
                    {"op":"move","x":250,"y":90},{"op":"up"}
                ]),
            )
        });
        wait_event(0x201);
        let state = worker.handover(4).unwrap();
        let result = old.join().unwrap();
        assert_eq!(result["error"], "handover", "{result}");
        assert_eq!(result["done"], 2);
        assert_eq!(result["sent"], true);
        assert_eq!(state["input"]["buttons"], json!([1]), "{state}");
        assert_eq!(state["lastInput"]["actionID"], result["actionID"]);
        assert_eq!(state["lastInput"]["owner"], 1);
        assert_eq!(send(&delayed, json!([{"op":"up"}]))["error"], "stale_owner");
        let finish = send(
            &worker.proposal(None),
            json!([{"op":"move","x":155,"y":90},{"op":"up"}]),
        );
        assert_eq!(finish["ok"], true, "{finish}");
        let events = wait_event(0x202);
        println!("receiver drag events {events:?}");
        assert_eq!(events.iter().filter(|e| e[0] == 0x201).count(), 1);
        assert!(events.iter().any(|e| e[0] == 0x202 && e[3] == 155));
        assert!(!events.iter().any(|e| e[0] == 0x200 && e[3] == 250));

        let ticket = worker.proposal(None);
        let held = scope.spawn(move || {
            send(
                &ticket,
                json!([
                    {"op":"keyDown","key":"ShiftLeft"},{"op":"wait","ms":3500},
                    {"op":"key","key":"KeyZ"},{"op":"keyUp","key":"ShiftLeft"}
                ]),
            )
        });
        wait_event(0x100);
        steer.store(true, Ordering::Release);
        let result = held.join().unwrap();
        assert_eq!(result["error"], "user_steered", "{result}");
        assert_eq!(result["released"], true);
        let events = wait_event(0x101);
        assert!(events.iter().any(|e| e[0] == 0x101 && e[1] == 16));
        assert!(!events.iter().any(|e| e[0] == 0x100 && e[1] == 90));
    });
    steer.store(false, Ordering::Release);
    let ticket = worker.proposal(None);
    let queued = worker.proposal(None);
    let mut watch = worker.watch(&ticket).unwrap();
    assert!(!watch.request_handover());
    assert_eq!(tell("trace"), "ready");
    thread::scope(|scope| {
        let call = scope.spawn(|| {
            send(
                &ticket,
                json!([
                    {"op":"key","key":"KeyA"},{"op":"wait","ms":3500},{"op":"key","key":"KeyB"}
                ]),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let trace: Vec<Value> = serde_json::from_str(&tell("events")).unwrap();
            if trace.iter().any(|e| e[0] == 0x101 && e[1] == 65) {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        // Flush any hover/drag repaint from the previous batch first.
        let _ = watch.changed(&cancel);
        assert_eq!(tell("advance"), "next");
        loop {
            if let Ok(Some((progress, png))) = watch.changed(&cancel) {
                assert!(png.starts_with(b"\x89PNG"));
                assert_eq!(progress["op"], "wait");
                println!("changed while waiting {progress}");
                assert!(watch.request_handover());
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        let reply = call.join().unwrap();
        assert_eq!(reply["error"], "handover", "{reply}");
        assert_eq!(reply["done"], 1);
        assert_eq!(
            send(&queued, json!([{"op":"key","key":"KeyB"}]))["error"],
            "stale_owner"
        );
        let state = worker.handover(1).unwrap();
        assert_eq!(state["generation"], 2);
        assert_eq!(state["lastInput"]["nextStep"], 2);
        assert_eq!(
            send(&worker.proposal(None), json!([{"op":"key","key":"KeyC"}]))["ok"],
            true
        );
        assert!(!watch.request_handover());
        let trace: Vec<Value> = serde_json::from_str(&tell("events")).unwrap();
        assert!(trace.iter().any(|e| e[0] == 0x101 && e[1] == 67));
        assert!(!trace.iter().any(|e| e[0] == 0x100 && e[1] == 66));
    });
    // The primary stream is disabled. Both native changes, including the
    // second change after refresh, must still invalidate a keyboard proposal.
    let read = |ticket: &WorkerSubmission, action: &str| {
        execute_worker_tool_call(
            &client,
            &tools,
            "vision",
            json!({"action":action}),
            &cancel,
            Some(ticket),
        )
        .0
    };
    let view = read(&worker.proposal(None), "view");
    let mut image = view.data["imageID"].as_str().unwrap().to_owned();
    for _ in 0..2 {
        let version = read(&worker.proposal(None), "status").data["vision"]["version"]
            .as_u64()
            .unwrap();
        assert_eq!(tell("advance"), "next");
        let deadline = Instant::now() + Duration::from_secs(2);
        while read(&worker.proposal(None), "status").data["vision"]["version"] == version {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(15));
        }
        let result = send(
            &worker.proposal(Some(image.clone())),
            json!([{"op":"key","key":"KeyD"}]),
        );
        assert_eq!(result["error"], "stale_image", "{result}");
        assert_eq!(result["sent"], false);
        let next = result["imageID"].as_str().unwrap().to_owned();
        assert_ne!(image, next);
        image = next;
    }
    let events: Vec<Value> = serde_json::from_str(&tell("events")).unwrap();
    assert!(!events.iter().any(|e| e[0] == 0x100 && e[1] == 68));
    // A stop between two tools must also release keys, without disconnect.
    assert_eq!(
        send(
            &worker.proposal(None),
            json!([{"op":"keyDown","key":"ShiftLeft"}])
        )["ok"],
        true
    );
    assert!(client.release_input().unwrap());
    assert!(!client.release_input().unwrap());
    assert!(client.is_connected());
    assert_eq!(
        serde_json::from_str::<Value>(&tell("stats")).unwrap()["foreground"],
        false
    );
    drop(worker);
    client.close();
    drop(input);
    assert!(receiver.wait().unwrap().success());
}
