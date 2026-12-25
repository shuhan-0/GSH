//! Parity test suite for gsh-local-engine (100% headless, zero windows).
use gsh_local_engine::{
    assistant::{build_flow, describe, SteerRecord, StepRecord},
    live::{
        build_system_turn, format_gemma4_declarations, model_files, observation_packet, LiveFrame,
        SteerItem, ToolFeedback, MEDIA_AUDIO_BUF, MEDIA_IMAGE, PROFILE_KEYS,
    },
    parse::{close_open_tag, literal, parse_call, parse_gemma_call},
    voice::pcm16_to_wav,
};
use serde_json::{json, Map, Value};
use std::{collections::HashMap, path::Path, sync::atomic::AtomicBool};

fn sample_tools() -> HashMap<String, Value> {
    let mut m = HashMap::new();
    m.insert(
        "vision".into(),
        json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["windows", "connect", "browser", "view", "elements", "context", "wait", "recall", "disconnect"] },
                "url": { "type": "string" },
                "document": { "type": "boolean" }
            }
        }),
    );
    m.insert(
        "screen".into(),
        json!({
            "type": "object",
            "properties": {
                "x": { "type": "integer" },
                "y": { "type": "integer" },
                "dy": { "type": "integer" },
                "text": { "type": "string" },
                "replace": { "type": "boolean" },
                "key": { "type": "string" }
            }
        }),
    );
    m.insert(
        "gsh".into(),
        json!({
            "type": "object",
            "properties": {
                "op": { "type": "string", "enum": ["press", "set", "run", "check", "reveal", "center", "read"] },
                "role": { "type": "string" },
                "name": { "type": "string" },
                "text": { "type": "string" },
                "checked": { "type": "boolean" }
            }
        }),
    );
    m.insert(
        "annotate".into(),
        json!({
            "type": "object",
            "properties": {
                "clear": { "type": "boolean" },
                "ttlMs": { "type": "integer" },
                "marks": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "x": { "type": "integer" },
                            "y": { "type": "integer" },
                            "width": { "type": "integer" },
                            "height": { "type": "integer" }
                        }
                    }
                }
            }
        }),
    );
    m
}

fn as_json(c: gsh_local_engine::parse::ParsedCall) -> Value {
    json!({ "name": c.name, "args": Value::Object(c.args) })
}

#[test]
fn parse_call_matches_js_gemma_aliases_json_and_coercion() {
    let tools = sample_tools();

    let call = r#"call:annotate{marks:[{color:<|"|>blue<|"|>,height:48,label:<|"|>点击登录<|"|>,type:<|"|>box<|"|>,width:120,x:80,y:40},],ttlMs:12000,}"#;
    assert_eq!(
        as_json(parse_call(call, &tools).unwrap()),
        json!({
            "name": "annotate",
            "args": {
                "marks": [{ "color": "blue", "height": 48, "label": "点击登录", "type": "box", "width": 120, "x": 80, "y": 40 }],
                "ttlMs": 12000
            }
        })
    );

    // gsh verb aliases + check defaults
    assert_eq!(
        as_json(parse_call(r#"call:gsh{op:<|"|>click<|"|>,name:<|"|>Submit<|"|>}"#, &tools).unwrap()),
        json!({ "name": "gsh", "args": { "op": "press", "name": "Submit" } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:gsh{action:<|"|>type<|"|>,name:<|"|>Key<|"|>,text:<|"|>KEY-1<|"|>}"#, &tools).unwrap()),
        json!({ "name": "gsh", "args": { "op": "set", "name": "Key", "text": "KEY-1" } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:gsh{op:<|"|>check<|"|>,name:<|"|>我已核对<|"|>}"#, &tools).unwrap()),
        json!({ "name": "gsh", "args": { "op": "check", "name": "我已核对", "role": "AXCheckBox", "checked": true } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:gsh{op:<|"|>toggle<|"|>,name:<|"|>同意<|"|>,checked:false}"#, &tools).unwrap()),
        json!({ "name": "gsh", "args": { "op": "check", "name": "同意", "role": "AXCheckBox", "checked": false } })
    );

    // screen direction / deltaY / extra-key cleanup / float rounding
    assert_eq!(
        as_json(parse_call(r#"call:screen{action:<|"|>scroll<|"|>,direction:<|"|>down<|"|>,amount:450}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "dy": 450 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:screen{direction:<|"|>up<|"|>}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "dy": -500 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:screen{deltaY:<|"|>320<|"|>}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "dy": 320 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:screen{action:<|"|>click<|"|>,x:120.4,y:88.6}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "x": 120, "y": 89 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:screen{action:<|"|>scroll_down<|"|>,pixels:600,dx:0}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "dy": 600 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:screen{scroll_y:350,scroll_direction:<|"|>up<|"|>}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "dy": -350 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:screen{scroll_down:500}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "dy": 500 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:screen{scroll_up:300}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "dy": -300 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:screen{scrollDown:true}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "dy": 500 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:gsh{op:<|"|>set<|"|>,name:<|"|>Key<|"|>,value:<|"|>KEY-9<|"|>}"#, &tools).unwrap()),
        json!({ "name": "gsh", "args": { "op": "set", "name": "Key", "text": "KEY-9" } })
    );
    assert_eq!(
        as_json(
            parse_call(
                r#"call:screen{action:<|"|>drag<|"|>,startX:100,startY:120,endX:300,endY:240,duration_ms:250}"#,
                &tools
            )
            .unwrap()
        ),
        json!({ "name": "screen", "args": { "x": 100, "y": 120, "toX": 300, "toY": 240, "durationMs": 250 } })
    );
    assert_eq!(
        as_json(
            parse_call(
                r#"call:annotate{type:<|"|>ask<|"|>,title:<|"|>确认<|"|>,message:<|"|>要保存吗？<|"|>,choices:[<|"|>保存<|"|>,<|"|>取消<|"|>]}"#,
                &tools
            )
            .unwrap()
        ),
        json!({
            "name": "annotate",
            "args": {
                "marks": [{
                    "type": "question",
                    "title": "确认",
                    "label": "要保存吗？",
                    "options": ["保存", "取消"]
                }]
            }
        })
    );
    assert_eq!(
        as_json(
            parse_call(
                r#"call:vision{action:<|"|>elements<|"|>,document:<|"|>Latest News<|"|>}"#,
                &tools
            )
            .unwrap()
        ),
        json!({ "name": "vision", "args": { "action": "elements", "document": true } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:vision{action:<|"|>elements<|"|>,document:1}"#, &tools).unwrap()
        ),
        json!({ "name": "vision", "args": { "action": "elements", "document": true } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:vision{action:<|"|>open<|"|>,url:<|"|>https://www.python.org/<|"|>}"#, &tools).unwrap()
        ),
        json!({ "name": "vision", "args": { "action": "browser", "url": "https://www.python.org/" } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:vision{action:<|"|>elements<|"|>,url:<|"|>https://www.python.org/<|"|>}"#, &tools).unwrap()
        ),
        json!({ "name": "vision", "args": { "action": "elements" } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:gsh{op:<|"|>press<|"|>,ref:<|"|>@12<|"|>,name:<|"|>Submit<|"|>}"#, &tools).unwrap()
        ),
        json!({ "name": "gsh", "args": { "op": "press", "ref": "@12" } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:gsh{op:<|"|>check<|"|>,ref:<|"|>我已核对<|"|>}"#, &tools).unwrap()
        ),
        json!({ "name": "gsh", "args": { "op": "check", "name": "我已核对", "role": "AXCheckBox", "checked": true } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:gsh{op:<|"|>check<|"|>,contains:<|"|>我已核对<|"|>}"#, &tools).unwrap()
        ),
        json!({ "name": "gsh", "args": { "op": "check", "name": "我已核对", "role": "AXCheckBox", "checked": true } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:gsh{op:<|"|>read<|"|>,name:<|"|>Latest News<|"|>}"#, &tools).unwrap()
        ),
        json!({ "name": "gsh", "args": { "op": "read", "contains": "Latest News", "mode": "text", "as": "text" } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:screen{x:100,y:200,key:<|"|>click<|"|>}"#, &tools).unwrap()
        ),
        json!({ "name": "screen", "args": { "x": 100, "y": 200 } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:annotate{clear:true,position:<|"|>bottom<|"|>}"#, &tools).unwrap()
        ),
        json!({ "name": "annotate", "args": { "clear": true } })
    );
    assert_eq!(
        as_json(
            parse_call(r#"call:annotate{marks:[{type:<|"|>box<|"|>,x:10,y:20,width:50,height:30,options:[]}]}"#, &tools).unwrap()
        ),
        json!({ "name": "annotate", "args": { "marks": [{ "type": "box", "x": 10, "y": 20, "width": 50, "height": 30 }] } })
    );

    // JSON fallback, shorthand tools, unicode escapes, bare call, unknown error
    assert_eq!(
        as_json(parse_call(r#"{"name":"screen","arguments":{"dy":"500"}}"#, &tools).unwrap()),
        json!({ "name": "screen", "args": { "dy": 500 } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:browser{url:<|"|>https://example.org/<|"|>}"#, &tools).unwrap()),
        json!({ "name": "vision", "args": { "action": "browser", "url": "https://example.org/" } })
    );
    assert_eq!(
        as_json(parse_call(r#"call:press{name:<|"|>OK<|"|>}"#, &tools).unwrap()),
        json!({ "name": "gsh", "args": { "op": "press", "name": "OK" } })
    );
    assert_eq!(
        as_json(parse_gemma_call(r#"call:screen{dy:+500,replace:false,text:"C:\\Users\\u\u4e2d"}"#).unwrap().unwrap()),
        json!({ "name": "screen", "args": { "dy": 500, "replace": false, "text": "C:\\Users\\u中" } })
    );
    assert_eq!(
        as_json(parse_gemma_call("call:screen").unwrap().unwrap()),
        json!({ "name": "screen", "args": {} })
    );
    assert!(parse_call("call:unknown{}", &tools)
        .unwrap_err()
        .contains("Unknown tool"));
}

#[test]
fn close_tags_literal_and_profiles_match_js() {
    assert_eq!(close_open_tag("think"), "\n<channel|>\n");
    assert_eq!(close_open_tag("call"), "<tool_call|>\n");
    assert_eq!(close_open_tag("none"), "");
    assert_eq!(literal("<|tool_call>hi<tool_call|>"), "＜|tool_call>hi<tool_call|＞");
    assert!(PROFILE_KEYS.contains(&"gemma4"));
    assert_eq!(model_files("gemma4", Path::new("models")).unwrap().len(), 2);
}

#[test]
fn gemma4_native_declarations_and_observation_packet_match_canonical_template() {
    let tools = gsh_core::mcp::tools(false, true, true);
    let decls = format_gemma4_declarations(&tools);
    assert!(decls.contains("<|tool>declaration:vision{description:<|\"|>"));
    assert!(decls.contains("<|tool>declaration:screen{description:<|\"|>"));
    assert!(decls.contains("<|tool>declaration:gsh{description:<|\"|>"));
    assert!(decls.contains("<|tool>declaration:annotate{description:<|\"|>"));
    assert!(decls.contains("document:{description:<|\"|>"));
    assert!(decls.contains("type:<|\"|>BOOLEAN<|\"|>"));
    assert!(decls.contains("type:<|\"|>OBJECT<|\"|>}}<tool|>"));

    let sys = build_system_turn("You are GSH.", &tools, true);
    assert!(sys.starts_with("<|turn>system\n<|think|>\nYou are GSH.<|tool>declaration:"));
    assert!(sys.ends_with("<tool|><turn|>\n"));

    let fb = ToolFeedback {
        texts: vec![r#"{"ok":true,"count":2}"#.into()],
        images: vec![vec![1, 2, 3], vec![4, 5]],
    };
    let pkt = observation_packet(0, &fb, true, "vision", &[], "");
    assert_eq!(pkt.op, 2);
    assert_eq!(pkt.arg, 0);
    assert_eq!(pkt.frames.len(), 2);
    assert_eq!(pkt.frames[0].kind, MEDIA_IMAGE);
    assert_eq!(
        pkt.frames[0].text,
        r#"<|tool_response>response:vision{count:2,ok:true,image:"#
    );
    assert_eq!(pkt.frames[1].text, ",");
    assert_eq!(pkt.after, "}<tool_response|>");

    // With thinking + live text + native audio steer
    let steers = vec![SteerItem {
        text: "改点取消".into(),
        audio_wav: Some(vec![9, 9]),
        at: 100,
    }];
    let pkt2 = observation_packet(3, &fb, false, "delegate", &steers, "");
    assert_eq!(pkt2.arg, 1);
    assert_eq!(pkt2.frames.len(), 3);
    assert_eq!(pkt2.frames[2].kind, MEDIA_AUDIO_BUF);
    assert!(pkt2.frames[2]
        .text
        .contains("<turn|>\n<|turn>user\n[实时补充] 改点取消\n"));
    assert_eq!(pkt2.after, "<turn|>\n<|turn>model\n<|channel>thought\n");
}

#[test]
fn describe_labels_match_js_exactly() {
    let d = |tool: &str, val: Value| {
        let map: Map<String, Value> = val.as_object().cloned().unwrap_or_default();
        describe(tool, &map)
    };
    assert_eq!(d("screen", json!({"dy": 400})), "向下滚动 400");
    assert_eq!(d("screen", json!({"dy": -200})), "向上滚动 200");
    assert_eq!(d("screen", json!({"x": 120, "y": 240})), "点击 (120, 240)");
    assert_eq!(d("screen", json!({"x": 10, "y": 20, "text": "secret"})), "点击并输入");
    assert_eq!(d("screen", json!({"key": "enter"})), "按键 enter");
    assert_eq!(
        d("vision", json!({"action": "browser", "url": "https://www.rust-lang.org/"})),
        "打开网页 · www.rust-lang.org"
    );
    assert_eq!(d("vision", json!({"action": "audio", "enable": true})), "系统音频");
    assert_eq!(d("gsh", json!({"op": "press", "name": "Search"})), "点击控件 · Search");
    assert_eq!(
        d("annotate", json!({"marks": [{"type": "box", "label": "登录按钮"}]})),
        "屏幕标注 · 登录按钮"
    );
    assert_eq!(d("annotate", json!({"clear": true})), "清除屏幕标注");
}

#[test]
fn build_flow_interleaves_steps_and_steers_across_utf8_and_emoji() {
    let first = "开始检查🚀";
    let second = "滚动完成";
    let full = format!("{first}{second}");
    let steps = vec![StepRecord {
        label: "打开网页".into(),
        tool: "vision".into(),
        start: 1,
        elapsed: None,
        offset: first.len(),
        ok: Some(true),
        image: None,
        error: None,
        observation: None,
    }];
    let steers = vec![SteerRecord {
        text: "改看文档页".into(),
        offset: first.len(),
        at: 2,
        kind: None,
    }];
    let flow = build_flow(&full, &steps, &steers);
    assert_eq!(flow.len(), 4);
    assert_eq!(flow[0], json!({ "text": first }));
    assert_eq!(flow[1]["label"], "打开网页");
    assert_eq!(flow[1]["ok"], true);
    assert_eq!(flow[2], json!({ "steer": "改看文档页" }));
    assert_eq!(flow[3], json!({ "text": second }));
}

#[test]
fn pcm16_to_wav_matches_js_header_and_validation() {
    let pcm = vec![0u8; 321]; // odd length aligns down to 320
    let wav = pcm16_to_wav(&pcm, 16000, 1).unwrap();
    assert_eq!(wav.len(), 364);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16000);
    assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 320);
    assert_eq!(pcm16_to_wav(&pcm, 0, 1).unwrap_err(), "invalid_sample_rate");
    assert_eq!(pcm16_to_wav(&pcm, 16000, 3).unwrap_err(), "invalid_channels");
}

#[test]
fn live_frame_meta_matches_js_format() {
    let f = LiveFrame {
        source: "window".into(),
        version: 3,
        image_id: "img_7".into(),
        image_size: Some([1280, 720]),
        change_rect: None,
        timestamp_ms: 0,
        png: vec![],
    };
    assert_eq!(f.format_meta(), "[实时画面 source=window imageSize=1280x720 imageID=img_7]\n");
}

#[test]
fn in_process_gsh_core_exposes_unified_tools_and_validates_without_node() {
    let tools = gsh_core::mcp::tools(false, cfg!(windows), cfg!(windows));
    let mut names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    names.sort_unstable();
    let expected = if cfg!(windows) {
        vec!["annotate", "gsh", "screen", "vision"]
    } else {
        vec!["gsh", "screen", "vision"]
    };
    assert_eq!(names, expected);

    let client = gsh_core::client::GshClient::new(gsh_core::client::ClientConfig::default());
    let cancel = AtomicBool::new(false);
    let (out, is_err) = gsh_core::mcp::execute_tool_call(
        &client,
        &tools,
        "screen",
        json!({ "x": 10, "y": 20 }),
        &cancel,
    );
    assert!(is_err);
    assert_eq!(out.data["error"], json!("connect_first"));
    let _ = client.close();
}
