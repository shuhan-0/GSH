//! Parity test suite for `gsh-core` and `gsh-mcp` covering 100% of:
//! - `GSH/Tests/context.test.mjs`
//! - `GSH/Tests/mcp.test.mjs`
//! - `DSH/visual-context/program.mjs` invariants
//! - Real stdio JSON-RPC 2.0 `gsh-mcp.exe` protocol & validation
use gsh_core::{
    chromium::{page_history, page_point},
    client::{browser_url, normalize_call, source_rect_to_image_units},
    context::{match_outcome, validate_context, ContextJournal},
    program::{execute_program, ActionOutcome, IoCaps, ProgramIo, ProgramStepError},
    screen::{compile_annotations, screen_steps, FrameMeta},
};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    sync::atomic::AtomicBool,
};

fn button(name: &str, r: &str) -> Value {
    json!({ "name": name, "role": "AXButton", "ref": r })
}

fn scan(items: Vec<Value>) -> Value {
    json!({ "complete": true, "items": items })
}

#[test]
fn context_deltas_compare_state_and_multiplicity_never_refs_or_values() {
    let mut j = ContextJournal::new();
    let mut a_priv = button("A", "transient-id");
    a_priv["value"] = json!("private");
    let a = j
        .capture(
            &scan(vec![a_priv, button("A", "transient-id"), button("B", "transient-id")]),
            &json!({}),
            None,
            None,
        )
        .unwrap();
    let serialized = serde_json::to_string(&a).unwrap();
    assert!(!serialized.contains("private"));
    assert!(!serialized.contains("transient-id"));

    let snap = a["snapshot"].as_str().unwrap().to_string();
    let query = json!({ "since": snap });
    assert_eq!(
        j.capture(
            &scan(vec![
                button("A", "new"),
                button("A", "transient-id"),
                button("B", "transient-id"),
            ]),
            &query,
            None,
            None,
        )
        .unwrap()["sameRows"],
        json!(true)
    );
    assert_eq!(
        j.capture(
            &scan(vec![button("B", "transient-id")]),
            &json!({ "since": snap, "filter": { "contains": "B" } }),
            None,
            None,
        )
        .unwrap()["items"],
        json!([["AXButton", "B"]])
    );
    assert_eq!(
        j.capture(
            &scan(vec![
                button("A", "t1"),
                button("B", "t2"),
                button("A", "t3"),
            ]),
            &query,
            None,
            None,
        )
        .unwrap()["reordered"],
        json!(true)
    );
    let mut b_dis = button("B", "t2");
    b_dis["enabled"] = json!(false);
    let b = j
        .capture(&scan(vec![button("A", "t1"), b_dis]), &query, None, None)
        .unwrap();
    assert_eq!(b["removed"], json!([["AXButton", "A"], ["AXButton", "B"]]));
    assert_eq!(b["added"], json!([["AXButton", "B", { "enabled": false }]]));
    assert!(j
        .capture(&json!({ "complete": false, "items": [] }), &query, None, None)
        .unwrap()
        .get("removed")
        .is_none());

    let empty_journal = ContextJournal::new();
    assert_eq!(empty_journal.ensure_exists(&snap).unwrap_err().code, "snapshot_expired");
    for _ in 0..8 {
        let _ = j.capture(&scan(vec![]), &json!({}), None, None).unwrap();
    }
    assert_eq!(
        j.recall(&json!({ "snapshot": snap })).unwrap()["items"],
        a["items"]
    );
}

#[test]
fn context_journal_evicts_oldest_after_64_capacity() {
    let mut j = ContextJournal::new();
    let first = j
        .capture(&scan(vec![button("Old", "r0")]), &json!({}), None, None)
        .unwrap()["snapshot"]
        .as_str()
        .unwrap()
        .to_string();
    for i in 0..64 {
        let _ = j
            .capture(&scan(vec![button(&format!("New-{i}"), "r")]), &json!({}), None, None)
            .unwrap();
    }
    assert_eq!(j.ensure_exists(&first).unwrap_err().code, "snapshot_expired");
}

#[test]
fn context_compact_reply_keeps_oversized_evidence_recoverable() {
    let mut j = ContextJournal::new();
    let name = "测试🪟".repeat(2300);
    let evidence = json!([{ "as": "lookup", "items": [{ "role": "AXLink", "name": name }] }]);
    let c = j
        .capture(
            &scan(vec![button(&name, "r1"), button("B", "r2")]),
            &json!({ "filter": { "limit": 1 } }),
            Some(&evidence),
            None,
        )
        .unwrap();
    assert_eq!(c["clipped"], json!(true));
    assert_eq!(c["observationsStored"], json!(1));
    assert!(serde_json::to_string(&c).unwrap().len() < 500);

    let snap = c["snapshot"].as_str().unwrap();
    assert_eq!(
        j.recall(&json!({ "snapshot": snap, "offset": 1 })).unwrap()["items"][0][1],
        json!("B")
    );

    let mut offset = 0u64;
    let mut raw_full = String::new();
    loop {
        let r = j
            .recall(&json!({ "snapshot": snap, "raw": true, "offset": offset }))
            .unwrap();
        raw_full.push_str(r["chunk"].as_str().unwrap());
        match r.get("next").and_then(Value::as_u64) {
            Some(n) => offset = n,
            None => break,
        }
    }
    let parsed: Value = serde_json::from_str(&raw_full).unwrap();
    assert_eq!(parsed["observations"], evidence);
    assert_eq!(parsed["rows"][0][1], json!(name));
}

#[test]
fn context_until_validates_and_matches() {
    let q = json!({ "role": "AXButton", "name": "Complete", "enabled": true });
    let until = vec![json!({ "role": "AXStaticText", "contains": "Error" }), q.clone()];
    validate_context(&json!({ "until": until }), false).unwrap();
    let twenty: Vec<Value> = (0..20).map(|_| q.clone()).collect();
    validate_context(&json!({ "until": twenty, "timeoutMs": 90000 }), false).unwrap();

    assert!(match_outcome(&[button("Complete", "r")], &until).is_none());
    let mut enabled_btn = button("Complete", "r");
    enabled_btn["enabled"] = json!(true);
    assert_eq!(match_outcome(&[enabled_btn], &until).unwrap()["index"], json!(1));

    let mut bad = q.clone();
    bad["contains"] = json!("bad");
    assert_eq!(
        validate_context(&json!({ "until": [bad] }), false).unwrap_err().code,
        "invalid_until"
    );
    assert_eq!(
        validate_context(&json!({ "timeoutMs": 50 }), false).unwrap_err().code,
        "invalid_timeout"
    );
}

#[test]
fn screen_uses_image_thousandths_positive_down_dy_drag_and_literal_text() {
    let frame = FrameMeta {
        image_id: "f1".into(),
        image_size: [1024, 748],
        size: [1024.0, 748.0],
        pixels: [0.0, 0.0, 1024.0, 748.0],
    };
    let plan = screen_steps(&json!({"actions":[
        {"op":"click","x":850,"y":920},
        {"op":"type","text":"name\nclick 40 50"},
        {"op":"scroll","dy":400},
        {"op":"drag","x":10,"y":20,"toX":40,"toY":90,"durationMs":300}
    ],"waitMs":120}), Some(&frame)).unwrap();
    assert_eq!(plan.steps[0]["x"], 0.85);
    assert_eq!(plan.steps[0]["y"], 0.92);
    assert_eq!(plan.steps[1]["text"], "name\nclick 40 50");
    assert_eq!(plan.steps[2]["delta"], -400);
    assert_eq!(plan.steps[2]["x"], 0.5);
    assert_eq!(plan.steps[3]["durationMs"], 300);
    assert_eq!(plan.steps[4]["ms"], 120);
    let outside = json!({"actions":[{"op":"click","x":1024,"y":373}]});
    assert_eq!(screen_steps(&outside,Some(&frame)).unwrap_err().code,"point_outside_image");
    assert_eq!(screen_steps(&outside,None).unwrap_err().code,"refresh_view_first");
}

#[test]
fn compile_annotations_maps_thousandths_and_guards_bounds() {
    let frame = FrameMeta {
        image_id: "f1".into(),
        image_size: [1000, 500],
        size: [2000.0, 1000.0],
        pixels: [0.0, 0.0, 2000.0, 1000.0],
    };
    let compiled = compile_annotations(
        &json!({
            "marks": [
                { "type": "box", "x": 100, "y": 50, "width": 200, "height": 100, "label": "按钮", "color": "blue" },
                { "type": "arrow", "x": 500, "y": 250, "toX": 200, "toY": 100, "color": "red" },
                { "type": "circle", "x": 300, "y": 200, "radius": 50 },
                { "type": "pin", "x": 400, "y": 150, "badge": "1", "label": "第一步" }
            ],
            "ttlMs": 8000
        }),
        Some(&frame),
    )
    .unwrap();
    assert_eq!(compiled["marks"].as_array().unwrap().len(), 4);
    assert!((compiled["marks"][0]["x"].as_f64().unwrap() - 0.1).abs() < 1e-9);
    assert!((compiled["marks"][0]["width"].as_f64().unwrap() - 0.2).abs() < 1e-9);
    assert!((compiled["marks"][2]["radius"].as_f64().unwrap() - 0.05).abs() < 1e-9);
    assert_eq!(compiled["ttlMs"], json!(8000));
    assert_eq!(compile_annotations(&json!({ "clear": true }), None).unwrap(), json!({ "clear": true }));
    assert_eq!(
        compile_annotations(
            &json!({ "clear": true, "replace": false, "marks": [{ "type": "pin", "x": 10, "y": 10 }] }),
            Some(&frame),
        )
        .unwrap()["replace"],
        json!(true)
    );

    let cropped = FrameMeta {
        image_id: "f2".into(),
        image_size: [200, 500],
        size: [2000.0, 500.0],
        pixels: [0.0, 0.0, 200.0, 500.0],
    };
    let circle = compile_annotations(
        &json!({ "marks": [{ "type": "circle", "x": 100, "y": 250, "radius": 50 }] }),
        Some(&cropped),
    )
    .unwrap();
    assert!((circle["marks"][0]["radius"].as_f64().unwrap() - 0.02).abs() < 1e-9);

    assert_eq!(
        compile_annotations(
            &json!({ "marks": [{ "type": "box", "x": 1000, "y": 10, "width": 10, "height": 10 }] }),
            Some(&frame),
        )
        .unwrap_err()
        .code,
        "point_outside_image"
    );
    assert_eq!(
        compile_annotations(&json!({ "marks": [{ "type": "box", "x": 10, "y": 10 }] }), Some(&frame))
            .unwrap_err()
            .code,
        "invalid_mark_size"
    );
    assert_eq!(
        compile_annotations(&json!({ "marks": [{ "type": "arrow", "x": 10, "y": 10 }] }), Some(&frame))
            .unwrap_err()
            .code,
        "arrow_target_required"
    );

    // Skydive-style reply & question cards: optional x/y, work even without a cached frame when unanchored.
    let unanchored = compile_annotations(
        &json!({
            "marks": [{
                "type": "question",
                "title": "请确认",
                "text": "要保存还是取消？",
                "options": ["保存", "取消"],
                "position": "top"
            }]
        }),
        None,
    )
    .unwrap();
    assert_eq!(unanchored["marks"][0]["type"], json!("question"));
    assert_eq!(unanchored["marks"][0]["label"], json!("要保存还是取消？"));
    assert_eq!(unanchored["marks"][0]["options"], json!(["保存", "取消"]));
    assert!(unanchored["marks"][0].get("x").is_none());

    let anchored = compile_annotations(
        &json!({
            "marks": [{
                "type": "reply",
                "x": 500,
                "y": 250,
                "label": "概览码是 SIMPLE-4021"
            }]
        }),
        Some(&frame),
    )
    .unwrap();
    assert!((anchored["marks"][0]["x"].as_f64().unwrap() - 0.5).abs() < 1e-6);
    assert!((anchored["marks"][0]["y"].as_f64().unwrap() - 0.25).abs() < 1e-6);

    assert_eq!(
        compile_annotations(&json!({ "marks": [{ "type": "reply" }] }), None)
            .unwrap_err()
            .code,
        "card_text_required"
    );
    assert_eq!(
        compile_annotations(&json!({ "marks": [{ "type": "reply", "x": 10, "label": "hi" }] }), Some(&frame))
            .unwrap_err()
            .code,
        "point_required"
    );
}

#[test]
fn browser_url_and_source_rect_to_image_units_edge_cases() {
    if cfg!(windows) {
        assert_eq!(
            browser_url(&json!({ "action": "browser", "url": "rustlang.org", "document": true })).unwrap(),
            "https://rustlang.org/"
        );
        assert_eq!(
            browser_url(&json!({ "action": "browser", "url": "localhost:8080/a?x=1#b" })).unwrap(),
            "http://localhost:8080/a?x=1#b"
        );
        assert_eq!(
            browser_url(&json!({ "action": "browser", "url": "127.0.0.1:5000" })).unwrap(),
            "http://127.0.0.1:5000/"
        );
        assert_eq!(
            browser_url(&json!({ "action": "browser", "url": "[::1]:8080" })).unwrap(),
            "http://[::1]:8080/"
        );
        assert_eq!(
            browser_url(&json!({ "action": "browser", "url": "example.com:8443/p?q=1" })).unwrap(),
            "https://example.com:8443/p?q=1"
        );
        assert_eq!(
            browser_url(&json!({ "action": "browser", "url": "javascript:alert(1)" })).unwrap_err().code,
            "http_url_required"
        );
        assert_eq!(
            browser_url(&json!({ "action": "browser", "url": "file:///C:/Windows" })).unwrap_err().code,
            "http_url_required"
        );
        assert_eq!(
            browser_url(&json!({ "action": "browser", "url": "https://user:pass@example.com/" }))
                .unwrap_err()
                .code,
            "http_url_required"
        );
    }
    let frame = FrameMeta {
        image_id: "f1".into(),
        size: [2000.0, 1000.0],
        pixels: [0.0, 0.0, 2000.0, 1000.0],
        image_size: [1000, 500],
    };
    assert_eq!(source_rect_to_image_units([1.0, 0.0, 2.0, 10.0], &frame), Some([0, 0, 2, 10]));
}

#[test]
fn single_and_batched_calls_have_the_same_meaning() {
    for (tool, action) in [
        ("control", json!({"op":"set","role":"textfield","name":"Query","text":"example"})),
        ("control", json!({"op":"press","ref":"@id"})),
        ("screen", json!({"op":"scroll","dy":350})),
        ("screen", json!({"op":"click","x":12,"y":13})),
    ] {
        assert_eq!(normalize_call(tool, &action).unwrap(),
            normalize_call(tool, &json!({"actions":[action]})).unwrap());
    }
    assert_eq!(normalize_call("control", &json!({"op":"press","role":"button","name":"Next"})).unwrap()["actions"][0]["role"],"AXButton");
    assert_eq!(normalize_call("vision",&json!({"action":"elements","query":"Open","feedback":"context"})).unwrap_err().code, "invalid_feedback");
    assert_eq!(
        normalize_call("vision", &json!({ "action": "browser", "timeoutMs": 2300 })).unwrap(),
        json!({ "action": "browser", "ms": 2300 })
    );
    let page = json!({ "action": "browser", "url": "https://example.org/" });
    let mut page_full = page.clone();
    page_full["full"] = json!(true);
    assert_eq!(normalize_call("vision", &page_full).unwrap(), page);
    let wait = json!({ "action": "browser", "timeoutMs": 2300, "until": [{ "role": "AXLink", "name": "Docs" }] });
    assert_eq!(normalize_call("vision", &wait).unwrap(), wait);
}

#[test]
fn direct_client_audio_requires_opt_in_before_connection() {
    let client = gsh_core::client::GshClient::new(Default::default());
    let err = client.call("vision", json!({"action":"audio","enable":true}), &AtomicBool::new(false)).err().unwrap();
    assert_eq!(err.code, "audio_disabled");
}

#[test]
fn page_input_geometry_and_history_without_fallback() {
    let view = [1200.0, 900.0];
    let bounds = Some([0.0, 100.0, 1200.0, 800.0]);
    let port = json!({ "clientWidth": 585, "clientHeight": 400 });
    let at = |x: f64, y: f64| page_point(x / 1200.0, y / 900.0, view, bounds, Some(&port));
    assert_eq!(at(600.0, 450.0).unwrap(), (300.0, 175.0));
    assert_eq!(at(600.0, 60.0).unwrap_err().code, "outside_webpage");

    // Two 30px gutters at 2x display scaling. The CSS viewport and the
    // physical viewport exclude both gutters, unlike the document bounds.
    let mut metrics = json!({
        "visualViewport":{"clientWidth":1170,"clientHeight":770},
        "cssVisualViewport":{"clientWidth":585,"clientHeight":385,"scale":1}
    });
    let mapped = |m: &Value| page_point(0.95, 0.9, view, bounds, Some(m));
    assert_eq!(mapped(&metrics).unwrap(), (570., 355.));
    metrics["visualViewport"] = json!({"clientWidth":585,"clientHeight":385});
    metrics["cssVisualViewport"] = json!({"clientWidth":292.5,"clientHeight":192.5,"scale":2});
    assert_eq!(mapped(&metrics).unwrap(), (285., 177.5));
    metrics["visualViewport"]["clientWidth"] = json!(0);
    assert_eq!(mapped(&metrics).unwrap_err().code, "invalid_page_geometry");

    let mut sent = Vec::new();
    let mut send = |method: &str, args: Value| -> Result<Value, gsh_core::screen::CoreError> {
        if method == "Page.getNavigationHistory" {
            return Ok(json!({
                "currentIndex": 1,
                "entries": [
                    { "url": "https://a.invalid/", "id": 13 },
                    { "id": 8 },
                    { "url": "https://b.invalid/", "id": 3 }
                ]
            }));
        }
        let mut entry = args;
        entry["method"] = json!(method);
        sent.push(entry);
        Ok(json!({}))
    };

    page_history(&mut send, false).unwrap();
    page_history(&mut send, true).unwrap();
    assert_eq!(
        sent,
        vec![
            json!({ "method": "Page.navigateToHistoryEntry", "entryId": 13 }),
            json!({ "method": "Page.navigateToHistoryEntry", "entryId": 3 }),
        ]
    );
    assert_eq!(
        page_history(|_, _| Ok(json!({ "currentIndex": 0, "entries": [] })), false)
        .unwrap_err()
        .code,
        "no_page_history"
    );
}

#[test]
fn program_runner_handles_batch_check_skip_and_ambiguous_matches() {
    struct MockIo {
        checked: bool,
        presses: usize,
        scans: usize,
        text: String,
    }
    impl ProgramIo for MockIo {
        fn caps(&self) -> IoCaps {
            IoCaps::default()
        }
        fn elements(&mut self, _cancel: &AtomicBool) -> Result<Vec<Value>, ProgramStepError> {
            self.scans += 1;
            Ok(vec![
                json!({"role":"AXStaticText","name":"Open A","bounds":[10,130,40,20]}),
                json!({"role":"AXStaticText","name":"Open B","bounds":[10,160,40,20]}),
                json!({"role":"AXLink","name":"Open A","ref":"a","bounds":[10,130,40,20]}),
                json!({"role":"AXLink","name":"Open A","ref":"a2","bounds":[80,130,40,20]}),
                json!({"role":"AXLink","name":"Open All","ref":"other"}),
                json!({ "role": "AXTextField", "name": "Input", "ref": "f1", "bounds": [10, 10, 100, 20] }),
                json!({ "role": "AXCheckBox", "name": "Opt", "ref": "c1", "checked": self.checked, "bounds": [10, 40, 100, 20] }),
                json!({ "role": "AXButton", "name": "Cell 530", "ref": "b0", "bounds": [10, 70, 40, 20] }),
                json!({ "role": "AXButton", "name": "Cell 531", "ref": "b1", "bounds": [60, 70, 40, 20] }),
                json!({ "role": "AXStaticText", "name": format!("DONE {}", self.text), "bounds": [10, 100, 100, 20] }),
            ])
        }
        fn press(&mut self, item: &Value, _cancel: &AtomicBool) -> Result<ActionOutcome, ProgramStepError> {
            if item.get("ref").is_none() {
                return Err(ProgramStepError::code("element_not_actionable"));
            }
            self.presses += 1;
            if item["ref"] == json!("c1") {
                self.checked = !self.checked;
            }
            Ok(ActionOutcome {
                action_id: Some("a1".into()),
                raw: json!({ "ok": true, "result": "verified" }),
            })
        }
        fn set(&mut self, _item: &Value, text: &str, _cancel: &AtomicBool) -> Result<ActionOutcome, ProgramStepError> {
            self.text = text.to_string();
            if text == "truncated" {
                return Ok(ActionOutcome {
                    action_id: Some("write".into()),
                    raw: json!({"ok":true,"result":"dispatched","valueMatched":false}),
                });
            }
            Ok(ActionOutcome {
                action_id: Some("a2".into()),
                raw: json!({
                    "ok": true, "result": "sent", "observation": {"changed": false},
                    "via": "background", "documentScroll": {"dy": 0}, "foregroundChanged": true
                }),
            })
        }
        fn reveal(&mut self, _step: &Value, _cancel: &AtomicBool) -> Result<ActionOutcome, ProgramStepError> {
            unreachable!()
        }
        fn center(&mut self, _item: &Value, _cancel: &AtomicBool) -> Result<ActionOutcome, ProgramStepError> {
            unreachable!()
        }
    }

    let cancel = AtomicBool::new(false);
    let mut io = MockIo { checked: false, presses: 0, scans: 0, text: String::new() };
    let res = execute_program(
        &json!({
            "actions": [
                { "op": "set", "role": "AXTextField", "name": "Input", "text": "ok-123" },
                { "op": "check", "role": "AXCheckBox", "name": "Opt", "checked": true, "stableMs": 0 },
                { "op": "check", "role": "AXCheckBox", "name": "Opt", "checked": true, "stableMs": 0 },
                { "op": "wait", "role": "AXStaticText", "contains": "ok-123", "as": "receipt" }
            ]
        }),
        &mut io,
        &cancel,
    );
    assert_eq!(res["ok"], json!(true));
    assert_eq!(res["done"], json!(3));
    assert_eq!(res["foregroundChanged"], true);
    assert!(res.get("result").is_none());
    assert!(res.get("observation").is_none());
    assert_eq!(res["skipped"], json!(1));
    assert!(res.get("checked").is_none());
    assert_eq!(res["receipts"][1]["checked"], true);
    assert_eq!(res["receipts"][2]["checked"], true);
    assert_eq!(io.presses, 1);
    // "Op" also matches several links. Only the checkbox is eligible.
    let checked = execute_program(
        &json!({"actions":[{"op":"check","contains":"Op","checked":true,"stableMs":0}]}),
        &mut io, &cancel,
    );
    assert_eq!(checked["skipped"], 1);
    assert_eq!(checked["checked"], true);
    assert!(checked.get("actionID").is_none());
    assert_eq!(io.presses, 1);
    assert_eq!(res["observations"], json!([{ "as": "receipt", "role": "AXStaticText", "name": "DONE ok-123" }]));

    let amb = execute_program(
        &json!({ "actions": [{ "op": "press", "contains": "Cell 53" }] }),
        &mut io,
        &cancel,
    );
    assert_eq!(amb["error"], json!("ambiguous_element"));
    assert_eq!(amb["done"], json!(0));
    assert_eq!(amb["matches"].as_array().unwrap().len(), 2);
    let missing = execute_program(
        &json!({"actions":[{"op":"set","name":"Search","text":"do not type"}]}),
        &mut io, &cancel,
    );
    assert_eq!(missing["error"], "element_missing");
    assert_eq!(missing["candidates"], json!([{"role":"AXTextField","name":"Input","ref":"f1","bounds":[10,10,100,20]}]));
    assert_eq!(io.text, "ok-123");
    let timed_out = execute_program(
        &json!({"actions":[{"op":"press","name":"Search","ms":1}]}),
        &mut io, &cancel,
    );
    assert_eq!(timed_out["error"], "element_timeout");
    assert_eq!(timed_out["waitMs"], 1);
    assert_eq!(timed_out["stableMs"], 0);
    let similar = execute_program(
        &json!({"actions":[{"op":"press","name":"cell 53"}]}),
        &mut io, &cancel,
    );
    assert_eq!(similar["candidates"][0]["ref"], "b0");
    for (query, error) in [
        (json!({"contains":"Open"}), "ambiguous_element"),
        (json!({"name":"Open A"}), "element_not_actionable"),
    ] {
        let mut step = query;
        step["op"] = json!("press");
        step["role"] = json!("AXStaticText");
        let scans = io.scans;
        let out = execute_program(&json!({"actions":[step]}), &mut io, &cancel);
        assert_eq!(out["error"], error);
        assert_eq!(io.scans, scans + 1);
        assert_eq!(out["candidates"].as_array().unwrap().len(), 2);
        assert_eq!(out["candidates"][0]["ref"], "a");
        assert_eq!(out["candidates"][1]["ref"], "a2");
        assert_eq!(out["candidates"][1]["bounds"], json!([80,130,40,20]));
    }
    let conflicting = execute_program(
        &json!({"actions":[{"op":"press","name":"Cell 530","ref":"b1"}]}),
        &mut io, &cancel,
    );
    assert_eq!(conflicting["error"], "choose_ref_or_name");
    assert_eq!(io.presses, 1);
    let mut request = json!({"actions":[{"op":"set","name":"Input","text":"abc"}]});
    let single = execute_program(&request, &mut io, &cancel);
    assert_eq!(single["done"], 1);
    assert_eq!(single["foregroundChanged"], true);
    assert_eq!(single["actionID"], "a2");
    assert_eq!(single["result"], "sent");
    assert_eq!(single["observation"], json!({"changed":false}));
    assert_eq!(single["via"], "background");
    assert_eq!(single["documentScroll"], json!({"dy":0}));
    request["actions"] = json!([request["actions"][0], request["actions"][0]]);
    let repeated = execute_program(&request, &mut io, &cancel);
    assert_eq!(repeated["done"], 2);
    assert!(repeated.get("result").is_none());
    let partial = execute_program(
        &json!({"actions":[request["actions"][0], {"op":"press","name":"Missing"}]}),
        &mut io, &cancel,
    );
    assert_eq!(partial["done"], 1);
    assert_eq!(partial["foregroundChanged"], true);
    assert_eq!(partial["error"], "element_missing");
    let set = json!({"op":"set","name":"Input","text":"truncated"});
    for steps in [json!([set]), json!([set, {"op":"press","name":"Cell 530"}])] {
        let scans = io.scans;
        let failure = execute_program(&json!({"actions":steps}), &mut io, &cancel);
        assert_eq!(failure["error"], "value_mismatch");
        assert_eq!(failure["actionID"], "write");
        assert_eq!(failure["partial"]["result"], "dispatched");
        assert_eq!(failure["valueMatched"], false);
        assert_eq!(failure["sent"], true);
        assert_eq!(failure["done"], 0);
        assert_eq!(io.presses, 1);
        assert_eq!(io.scans, scans + 1);
    }
}

#[test]
fn real_stdio_gsh_mcp_exposes_unified_tools_and_validates_schema() {
    let exe = env!("CARGO_BIN_EXE_gsh-mcp");
    let mut child = Command::new(exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn gsh-mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut serial = 0u64;

    let mut rpc = |method: &str, params: Value| -> Value {
        serial += 1;
        let line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": serial,
            "method": method,
            "params": params
        }))
        .unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        let mut resp_line = String::new();
        reader.read_line(&mut resp_line).unwrap();
        let resp: Value = serde_json::from_str(&resp_line).unwrap();
        assert_eq!(resp["id"], json!(serial));
        resp["result"].clone()
    };

    let init = rpc(
        "initialize",
        json!({
            "clientInfo": { "name": "mcp_test", "version": "1" },
            "protocolVersion": "2025-06-18",
            "capabilities": {}
        }),
    );
    assert_eq!(init["serverInfo"]["name"], json!("gsh"));

    let mut names: Vec<String> = rpc("tools/list", json!({}))["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    let expected = if cfg!(windows) {
        vec!["annotate", "control", "screen", "vision"]
    } else {
        vec!["control", "screen", "vision"]
    };
    assert_eq!(names, expected);

    let mut call = |name: &str, args: Value| -> Value {
        let r = rpc("tools/call", json!({ "name": name, "arguments": args }));
        serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
    };

    for args in [
        json!({"op":"click","x":25,"y":75}),
        json!({"op":"type","text":"hello"}),
        json!({"actions":[{"op":"scroll","dy":300}]}),
    ] {
        assert_eq!(call("screen", args)["error"], json!("connect_first"));
    }
    for args in [json!({}), json!({"x":1,"y":2}), json!({"op":"key","actions":[{"op":"state"}]})] {
        assert_eq!(call("screen", args)["error"], "invalid_arguments");
    }
    assert_eq!(call("control",json!({"op":"press","mode":"text"}))["error"], "invalid_arguments");
    if cfg!(windows) {
        assert_eq!(call("annotate", json!({ "clear": true }))["error"], json!("connect_first"));
        let empty = call("annotate", json!({ "marks": [] }));
        assert_eq!(empty["error"], json!("invalid_marks"));
        assert!(empty["hint"].as_str().unwrap().contains("length between 1 and 32"));
    }
    assert_eq!(call("screen", json!({ "op":"click", "x": -10, "y": 1 }))["error"], json!("invalid_x"));
    let invalid = call("vision", json!({ "action": "hand" }));
    assert_eq!(invalid["error"], "invalid_action");
    let hint = invalid["hint"].as_str().unwrap();
    assert!(hint.contains("control") && hint.contains("screen"));
    assert_eq!(
        call("vision", json!({ "action": "connect", "display": "main" }))["error"],
        json!("invalid_arguments")
    );
    assert_eq!(
        call("vision", json!({ "action": "connect", "url": "https://example.org" }))["error"],
        json!("browser_action_required")
    );

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}
