//! End-to-end tests driving the real `rainy-host` binary with a local Mock LLM HTTP server over `/rpc`:
//! covers loopback auth & origin checks, one-shot `/rainy/ide/office-pdf`, streaming `StreamPatch` delivery,
//! read-before-write enforcement, `ask`-mode command approval via `chat.approve`, and context compaction.

mod common;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use common::{HostProcess, RpcSession, WsClient};
use rainy_protocol::chat::AssistantMessage;
use rainy_protocol::stream::{StreamPatch, apply_stream_patch};
use serde_json::{Value, json};

// ───────────────────────────── Local Mock LLM Server ─────────────────────────────

#[derive(Clone)]
enum MockAction {
    /// Stream text in timed chunks so Host emits incremental `StreamPatch` events.
    StreamText { chunks: Vec<String>, delay_ms: u64 },
    /// Emit one tool call with given id, name and JSON arguments string.
    ToolCall { id: String, name: String, arguments: String },
}

#[derive(Clone, Default)]
struct MockState {
    script: Arc<Mutex<VecDeque<MockAction>>>,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn mock_completions(State(state): State<MockState>, body: String) -> Response {
    if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
        state.requests.lock().unwrap().push(parsed);
    }
    let action = state.script.lock().unwrap().pop_front().unwrap_or(MockAction::StreamText {
        chunks: vec!["(default mock reply)".into()],
        delay_ms: 0,
    });
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<String, std::io::Error>>(16);
    tokio::spawn(async move {
        let send_chunk = |tx: &tokio::sync::mpsc::Sender<Result<String, std::io::Error>>, val: Value| {
            let line = format!("data: {}\n\n", val);
            let tx = tx.clone();
            async move {
                let _ = tx.send(Ok(line)).await;
            }
        };
        match action {
            MockAction::StreamText { chunks, delay_ms } => {
                for (idx, piece) in chunks.into_iter().enumerate() {
                    if idx > 0 && delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    send_chunk(
                        &tx,
                        json!({
                            "id": "chatcmpl-mock",
                            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": piece }, "finish_reason": null }]
                        }),
                    )
                    .await;
                }
                send_chunk(
                    &tx,
                    json!({
                        "id": "chatcmpl-mock",
                        "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                        "usage": { "prompt_tokens": 120, "completion_tokens": 24, "total_tokens": 144 }
                    }),
                )
                .await;
            }
            MockAction::ToolCall { id, name, arguments } => {
                send_chunk(
                    &tx,
                    json!({
                        "id": "chatcmpl-tool",
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "role": "assistant",
                                "tool_calls": [{
                                    "index": 0,
                                    "id": id,
                                    "type": "function",
                                    "function": { "name": name, "arguments": arguments }
                                }]
                            },
                            "finish_reason": null
                        }]
                    }),
                )
                .await;
                send_chunk(
                    &tx,
                    json!({
                        "id": "chatcmpl-tool",
                        "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }],
                        "usage": { "prompt_tokens": 150, "completion_tokens": 30, "total_tokens": 180 }
                    }),
                )
                .await;
            }
        }
        let _ = tx.send(Ok("data: [DONE]\n\n".to_owned())).await;
    });
    let stream = futures::stream::poll_fn(move |cx| rx.poll_recv(cx));
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
}

async fn start_mock_llm(script: Vec<MockAction>) -> (u16, MockState) {
    let state = MockState { script: Arc::new(Mutex::new(VecDeque::from(script))), requests: Arc::default() };
    let app = Router::new().route("/v1/chat/completions", post(mock_completions)).with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, state)
}

// ───────────────────────────── E2E Test Cases ─────────────────────────────

#[tokio::test]
async fn reasoning_level_reaches_openai_compatible_requests_after_create_and_model_changes() {
    let work = tempfile::tempdir().unwrap();
    let host = HostProcess::spawn_with_user_home(Some(work.path()));
    let mut rpc = RpcSession::new(WsClient::connect(host.port, &host.auth_cookie().await).await);
    let (port, mock) = start_mock_llm(vec![]).await;
    for (provider, model, thinking) in [
        ("effort-a", "gpt-5.5", Some("high")), ("effort-b", "gpt-5-mini", Some("minimal")),
        ("step", "step-5", None), ("grok", "grok-5-beta", None), ("kimi", "kimi-k3.2-flash", None),
        ("minimax", "MiniMax-M4", None), ("ling", "inclusionAI/Ling-3.3-flash", None),
    ] {
        rpc.call("models.configure", json!({
            "provider":provider, "baseURL":format!("http://127.0.0.1:{port}/v1"), "api":"openai-completions",
            "model":model, "local":true, "contextWindow":16000, "maxTokens":2048, "thinking":thinking
        })).await.unwrap();
    }
    let status = rpc.call("models.status", json!({})).await.unwrap();
    let saved = status["models"].as_array().unwrap().iter().find(|profile| profile["provider"] == "step").unwrap();
    assert!(saved["thinking"].is_null(), "following the model default should survive model configuration");
    let session = rpc.call("sessions.create", json!({
        "cwd":work.path(), "model":{"provider":"effort-a","model":"gpt-5.5","thinking":"high","thinkingLevel":"xhigh"}
    })).await.unwrap();
    let id = &session["id"];
    for (index, (provider, model, level, expected)) in [
        ("effort-a", "gpt-5.5", "xhigh", "xhigh"),
        ("effort-a", "gpt-5.5", "medium", "medium"),
        ("effort-a", "gpt-5.5", "off", "none"),
        ("effort-b", "gpt-5-mini", "minimal", "minimal"),
        ("step", "step-5", "", "high"),
        ("step", "step-5", "off", "low"),
        ("grok", "grok-5-beta", "", "medium"),
        ("grok", "grok-5-beta", "xhigh", "max"),
        ("kimi", "kimi-k3.2-flash", "xhigh", "xhigh"),
        ("minimax", "MiniMax-M4", "", "max"),
        ("ling", "inclusionAI/Ling-3.3-flash", "off", ""),
        ("ling", "inclusionAI/Ling-3.3-flash", "high", ""),
    ].into_iter().enumerate() {
        if index > 0 {
            let mut choice = serde_json::to_value(rainy_protocol::ModelSelection {
                provider: provider.into(), model: model.into(), thinking: (!level.is_empty()).then(|| level.into()),
            }).unwrap();
            choice["sessionId"] = id.clone();
            rpc.call("chat.setModel", choice).await.unwrap();
        }
        let text = format!("wire-check-{index}");
        rpc.call("chat.send", json!({"sessionId":id,"text":text})).await.unwrap();
        let mut committed = false;
        loop {
            let (name, data) = rpc.next_event(Duration::from_secs(15)).await;
            if data["sessionId"] != *id { continue; }
            if name == "session.entry" && data["entry"]["kind"] == "assistant" { committed = true; }
            if committed && name == "session.state" && data["status"] == "idle" { break; }
        }
        let requests = mock.requests.lock().unwrap();
        let sent = requests.iter().find(|r| r["messages"].as_array().and_then(|ms| ms.last()).is_some_and(|m| m.to_string().contains(&text))).unwrap();
        assert_eq!(sent["model"], model);
        if provider == "ling" {
            assert_eq!(sent["chat_template_kwargs"], json!({ "enable_thinking": level != "off" }));
            assert!(sent.get("reasoning_effort").is_none());
        } else {
            assert_eq!(sent["reasoning_effort"], expected, "{model} {level}");
        }
    }
}

#[tokio::test]
async fn read_pages_match_the_transcript_and_replay_across_turns() {
    let work = tempfile::tempdir().unwrap();
    let line = "let value = calculate(position, offset); // 计算偏移量";
    std::fs::write(work.path().join("sample.txt"), format!("{line}\r\n").repeat(2000)).unwrap();
    let host = HostProcess::spawn_with_user_home(Some(work.path()));
    let mut rpc = RpcSession::new(WsClient::connect(host.port, &host.auth_cookie().await).await);
    let ws = rpc.call("ide", json!({"op":"workspaces.open","path":work.path()})).await.unwrap();
    let (port, mock) = start_mock_llm(vec![
        MockAction::ToolCall { id: "page".into(), name: "read".into(), arguments: json!({"file_path":"sample.txt"}).to_string() },
        MockAction::StreamText { chunks: vec!["First page read.".into()], delay_ms: 0 },
    ]).await;
    rpc.call("models.configure", json!({
        "provider":"mock-page", "baseURL":format!("http://127.0.0.1:{port}/v1"), "api":"openai-completions",
        "model":"mock-1", "local":true, "contextWindow":128000, "maxTokens":2048
    })).await.unwrap();
    rpc.call("models.select", json!({ "provider": "mock-page", "model": "mock-1" })).await.unwrap();
    let created = rpc.call("sessions.create", json!({"workspaceId":ws["workspaceId"],"permission":"ask"})).await.unwrap();
    let id = &created["id"];
    let mut pages = Vec::new();
    for turn in 0..2 {
        rpc.call("chat.send", json!({"sessionId":id,"text":format!("Read page {turn}")})).await.unwrap();
        loop {
            let (event, data) = rpc.next_event(Duration::from_secs(15)).await;
            if data["sessionId"] != *id { continue; }
            if event == "session.entry" && data["entry"]["kind"] == "toolResult" {
                let entry = &data["entry"];
                assert_eq!(entry["isError"], false);
                let count = entry["details"]["lineCount"].as_u64().unwrap();
                let text = entry["content"][0]["text"].as_str().unwrap();
                if turn == 0 {
                    assert!(count > 0 && count < 300);
                    let next = count + 1;
                    assert!(text.contains(&format!("{count}: {line}\n\n")) && text.contains(&format!("Use offset={next} to continue.")));
                    mock.script.lock().unwrap().push_back(MockAction::ToolCall {
                        id: "range".into(), name: "read".into(), arguments: json!({"file_path":"sample.txt","offset":next,"limit":300}).to_string(),
                    });
                } else {
                    assert_eq!(count, 300);
                    let start = entry["details"]["offset"].as_u64().unwrap();
                    assert!(text.contains(&format!("<content>\n{start}: {line}\n")));
                }
                pages.push(text.to_owned());
            }
            if event == "session.state" && data["status"] == "idle" && pages.len() > turn { break; }
        }
    }
    assert_eq!(pages.len(), 2);
    let calls = mock.requests.lock().unwrap();
    let sent: Vec<_> = calls.last().unwrap()["messages"].as_array().unwrap().iter()
        .filter(|msg| msg["role"] == "tool").map(|msg| msg["content"].as_str().unwrap()).collect();
    assert_eq!(sent, pages);
}

#[tokio::test]
async fn project_collaboration_runs_local_members_once_per_request() {
    let work = tempfile::tempdir().unwrap();
    let host = HostProcess::spawn_with_user_home(Some(work.path()));
    let mut rpc = RpcSession::new(WsClient::connect(host.port, &host.auth_cookie().await).await);
    let ws = rpc.call("ide", json!({"op":"workspaces.open","path":work.path()})).await.unwrap();
    let id = &ws["workspaceId"];
    let (port, mock) = start_mock_llm(vec![]).await;
    let mut members = Vec::new();
    for name in ["Alice", "Bob"] {
        let provider = format!("local-{}", name.to_lowercase());
        rpc.call("models.configure", json!({
            "provider":provider, "baseURL":format!("http://127.0.0.1:{port}/v1"), "api":"openai-completions",
            "model":name, "local":true, "contextWindow":16000, "maxTokens":2048
        })).await.unwrap();
        members.push(json!({"name":name,"model":{"provider":provider,"model":name}}));
    }
    rpc.call("collab.configure", json!({"workspaceId":id,"revision":0,"members":members})).await.unwrap();
    rpc.call("collab.send", json!({"workspaceId":id,"text":"shared-task","revision":1})).await.unwrap();
    let view = rpc.wait_for_room(&json!({"workspaceId":id}), false).await;
    assert_eq!(view["posts"].as_array().unwrap().len(), 3);
    let calls = mock.requests.lock().unwrap();
    assert_eq!(calls.len(), 2);
    for call in calls.iter() {
        let messages = call["messages"].to_string();
        assert!(messages.contains("shared-task") && messages.contains("Alice") && messages.contains("Bob"));
    }
}

#[tokio::test]
async fn rpc_auth_origin_and_one_shot_office_pdf_e2e() {
    let host = HostProcess::spawn();
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{}", host.port);

    // 1. Bad launch token is refused.
    let bad_token = client.get(format!("{base}/?token=definitely-wrong")).send().await.unwrap();
    assert_eq!(bad_token.status(), StatusCode::FORBIDDEN);

    // 2. Unauthenticated HTTP route and WebSocket upgrade are refused.
    let unauth_pdf = client.get(format!("{base}/rainy/ide/office-pdf?token=abc")).send().await.unwrap();
    assert_eq!(unauth_pdf.status(), StatusCode::FORBIDDEN);
    let (ws_no_cookie, _) = WsClient::handshake(host.port, "/rpc", None, Some(&base)).await;
    assert_eq!(ws_no_cookie, 403);

    // 3. Exchange valid launch token for HttpOnly cookie.
    let cookie = host.auth_cookie().await;

    // 4. Forged Origin on /rpc upgrade is refused even with valid cookie.
    let (ws_bad_origin, _) = WsClient::handshake(host.port, "/rpc", Some(&cookie), Some("http://evil.example")).await;
    assert_eq!(ws_bad_origin, 403);

    // 5. Valid Cookie + same Origin upgrades /rpc and answers `app.info`.
    let (ws_ok, ws) = WsClient::handshake(host.port, "/rpc", Some(&cookie), Some(&base)).await;
    assert_eq!(ws_ok, 101);
    let mut rpc = RpcSession::new(ws.unwrap());
    let info = rpc.call("app.info", Value::Null).await.expect("app.info");
    assert_eq!(info["name"], "Rainy");

    // 6. One-shot `/rainy/ide/office-pdf` upload rejects non-PDF, accepts valid PDF, serves once and deletes.
    let bad_upload = client
        .post(format!("{base}/rainy/ide/office-pdf"))
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/pdf")
        .body("NOT A PDF")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_upload.status(), StatusCode::BAD_REQUEST);

    let pdf_bytes = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n".to_vec();
    let upload = client
        .post(format!("{base}/rainy/ide/office-pdf"))
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/pdf")
        .body(pdf_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::OK);
    let reg: rainy_protocol::OfficePdfRegistration = upload.json().await.unwrap();
    assert!(reg.url.starts_with("/rainy/ide/office-pdf?token="));

    let first_get = client
        .get(format!("{base}{}", reg.url))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(first_get.status(), StatusCode::OK);
    assert_eq!(first_get.headers().get(header::CONTENT_TYPE).unwrap(), "application/pdf");
    assert!(first_get.headers().get(header::CONTENT_SECURITY_POLICY).unwrap().to_str().unwrap().contains("sandbox"));
    assert_eq!(first_get.bytes().await.unwrap().as_ref(), pdf_bytes.as_slice());

    // Replaying the consumed one-shot token returns 404.
    let second_get = client
        .get(format!("{base}{}", reg.url))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(second_get.status(), StatusCode::NOT_FOUND);
}

fn assistant_text(msg: &AssistantMessage) -> String {
    msg.content
        .iter()
        .filter_map(|b| match b {
            rainy_protocol::chat::AssistantBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn mock_llm_rpc_streaming_patch_read_before_write_approval_and_compaction_e2e() {
    let shell_tool = if cfg!(windows) { "pwsh" } else { "bash" };
    let script = vec![
        // Turn 1: multi-chunk streamed reply (delay 75ms > 50ms throttle -> emits `StreamPatch` deltas).
        MockAction::StreamText {
            chunks: vec!["Hello ".into(), "Rainy ".into(), "流式".into(), "补丁!".into()],
            delay_ms: 75,
        },
        // Turn 2a: attempt `edit` BEFORE reading `note.txt` -> Host must reject (read-before-write).
        MockAction::ToolCall {
            id: "call_edit_unseen".into(),
            name: "edit".into(),
            arguments: json!({ "file_path": "note.txt", "old_string": "before", "new_string": "bad" }).to_string(),
        },
        // Turn 2b: now `read` `note.txt`.
        MockAction::ToolCall {
            id: "call_read_note".into(),
            name: "read".into(),
            arguments: json!({ "file_path": "note.txt" }).to_string(),
        },
        // Turn 2c: now `edit` `note.txt` succeeds.
        MockAction::ToolCall {
            id: "call_edit_ok".into(),
            name: "edit".into(),
            arguments: json!({ "file_path": "note.txt", "old_string": "before", "new_string": "after" }).to_string(),
        },
        // Turn 2d: final text for Turn 2.
        MockAction::StreamText { chunks: vec!["Edited note.txt safely.".into()], delay_ms: 0 },
        // Turn 3a: shell command under `ask` mode -> must pause for user approval.
        MockAction::ToolCall {
            id: "call_shell_ask".into(),
            name: shell_tool.into(),
            arguments: json!({ "command": "echo e2e-approved", "description": "Echo test" }).to_string(),
        },
        // Turn 3b: final text after approval.
        MockAction::StreamText { chunks: vec!["Command ran after approval.".into()], delay_ms: 0 },
    ];
    let (llm_port, mock_state) = start_mock_llm(script).await;
    let host = HostProcess::spawn();
    let cookie = host.auth_cookie().await;
    let base = format!("http://127.0.0.1:{}", host.port);
    let (code, ws) = WsClient::handshake(host.port, "/rpc", Some(&cookie), Some(&base)).await;
    assert_eq!(code, 101);
    let mut rpc = RpcSession::new(ws.unwrap());

    // Prepare workspace with `note.txt`.
    let project = tempfile::tempdir().unwrap();
    let note_path = project.path().join("note.txt");
    std::fs::write(&note_path, "before\n").unwrap();
    let ws_info = rpc
        .call("ide", json!({ "op": "workspaces.open", "path": project.path().to_string_lossy() }))
        .await
        .expect("open workspace");
    let workspace_id = ws_info["workspaceId"].as_str().unwrap().to_owned();

    // Configure & select mock OpenAI-compatible local model.
    rpc.call(
        "models.configure",
        json!({
            "provider": "mock-e2e",
            "label": "Mock E2E",
            "baseURL": format!("http://127.0.0.1:{llm_port}/v1"),
            "api": "openai-completions",
            "model": "mock-1",
            "local": true,
            "contextWindow": 16000,
            "maxTokens": 2048
        }),
    )
    .await
    .expect("configure model");
    rpc.call("models.select", json!({ "provider": "mock-e2e", "model": "mock-1" }))
        .await
        .expect("select model");

    // Create chat in `ask` permission mode.
    let created = rpc
        .call("sessions.create", json!({ "workspaceId": workspace_id, "permission": "ask" }))
        .await
        .expect("create session");
    let session_id = created["id"].as_str().unwrap().to_owned();

    // ── Turn 1: Verify streaming `StreamPatch` events and final committed assistant entry ──
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "Stream a greeting" }))
        .await
        .expect("send turn 1");
    let mut streamed: Option<AssistantMessage> = None;
    let mut committed_text: Option<String> = None;
    let mut saw_patch = false;
    loop {
        let (event, data) = rpc.next_event(Duration::from_secs(15)).await;
        if event == "session.stream" && data["sessionId"] == session_id {
            if let Some(patch_val) = data.get("patch") {
                let patch: StreamPatch = serde_json::from_value(patch_val.clone()).expect("valid StreamPatch");
                if let Some(copy) = streamed.as_mut() {
                    assert!(apply_stream_patch(copy, &patch), "StreamPatch must apply cleanly");
                    saw_patch = true;
                }
            } else if let Some(msg_val) = data.get("message") && !msg_val.is_null() {
                streamed = Some(serde_json::from_value(msg_val.clone()).expect("valid AssistantMessage"));
            }
        }
        if event == "session.entry" && data["sessionId"] == session_id && data["entry"]["kind"] == "assistant" {
            let msg: AssistantMessage = serde_json::from_value(data["entry"]["message"].clone()).expect("assistant entry");
            committed_text = Some(assistant_text(&msg));
        }
        if event == "session.state" && data["sessionId"] == session_id && data["status"] == "idle" {
            break;
        }
    }
    assert!(saw_patch, "expected at least one incremental StreamPatch during streaming");
    let streamed_text = assistant_text(streamed.as_ref().expect("streamed message"));
    assert!(
        "Hello Rainy 流式补丁!".starts_with(&streamed_text) && streamed_text.len() > "Hello ".len(),
        "streamed text must be a non-trivial prefix of full reply, got: {streamed_text}"
    );
    assert_eq!(committed_text.as_deref(), Some("Hello Rainy 流式补丁!"));

    // ── Turn 2: Read-before-write blocks blind edit, then read + edit succeeds ──
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "Update note.txt" }))
        .await
        .expect("send turn 2");
    let mut saw_unseen_edit_error = false;
    let mut saw_ok_edit = false;
    loop {
        let (event, data) = rpc.next_event(Duration::from_secs(15)).await;
        if event == "session.entry" && data["sessionId"] == session_id {
            let entry = &data["entry"];
            if entry["kind"] == "toolResult" && entry["toolCallId"] == "call_edit_unseen" {
                assert_eq!(entry["isError"], true, "edit before read must fail");
                let text = entry["content"][0]["text"].as_str().unwrap_or_default();
                assert!(text.contains("has not been read"), "unexpected error text: {text}");
                saw_unseen_edit_error = true;
            }
            if entry["kind"] == "toolResult" && entry["toolCallId"] == "call_edit_ok" {
                assert_eq!(entry["isError"], false, "edit after read must succeed");
                saw_ok_edit = true;
            }
        }
        if event == "session.state" && data["sessionId"] == session_id && data["status"] == "idle" {
            break;
        }
    }
    assert!(saw_unseen_edit_error, "missing failed toolResult for edit-before-read");
    assert!(saw_ok_edit, "missing succeeded toolResult for edit-after-read");
    assert_eq!(std::fs::read_to_string(&note_path).unwrap().replace("\r\n", "\n"), "after\n");

    // ── Turn 3: Shell command pauses for approval in `ask` mode, runs after `chat.approve` ──
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "Run echo command" }))
        .await
        .expect("send turn 3");
    let mut approved = false;
    let mut saw_shell_output = false;
    loop {
        let (event, data) = rpc.next_event(Duration::from_secs(15)).await;
        if event == "session.state" && data["sessionId"] == session_id {
            if !approved && let Some(approvals) = data["approvals"].as_array().filter(|a| !a.is_empty()) {
                assert_eq!(approvals[0]["toolCallId"], "call_shell_ask");
                assert_eq!(approvals[0]["reason"], "command");
                rpc.call(
                    "chat.approve",
                    json!({ "sessionId": session_id, "toolCallId": "call_shell_ask", "decision": "allow" }),
                )
                .await
                .expect("approve shell");
                approved = true;
            }
            if approved && data["status"] == "idle" {
                break;
            }
        }
        if event == "session.entry" && data["sessionId"] == session_id {
            let entry = &data["entry"];
            if entry["kind"] == "toolResult" && entry["toolCallId"] == "call_shell_ask" {
                assert_eq!(entry["isError"], false);
                let text = entry["content"][0]["text"].as_str().unwrap_or_default();
                assert!(text.contains("e2e-approved"), "unexpected shell output: {text}");
                saw_shell_output = true;
            }
        }
    }
    assert!(approved, "shell command in ask mode must trigger pending approval");
    assert!(saw_shell_output, "approved shell command must run and produce output");

    // ── Compaction: compact the accumulated multi-turn chat via `chat.compact` ──
    // Send two extra turns so the transcript has older turns beyond the kept tail.
    {
        let mut script = mock_state.script.lock().unwrap();
        script.push_back(MockAction::StreamText { chunks: vec!["Padding reply four. ".repeat(120)], delay_ms: 0 });
        script.push_back(MockAction::StreamText { chunks: vec!["Padding reply five. ".repeat(120)], delay_ms: 0 });
    }
    for prompt in ["Extra context message four ".repeat(80), "Extra context message five ".repeat(80)] {
        rpc.call("chat.send", json!({ "sessionId": session_id, "text": prompt })).await.expect("send padding");
        loop {
            let (event, data) = rpc.next_event(Duration::from_secs(15)).await;
            if event == "session.state" && data["sessionId"] == session_id && data["status"] == "idle" {
                break;
            }
        }
    }
    let compact_res = rpc.call("chat.compact", json!({ "sessionId": session_id })).await;
    assert!(compact_res.is_ok(), "chat.compact failed: {compact_res:?}");
    let snapshot = rpc.call("sessions.get", json!({ "sessionId": session_id })).await.expect("sessions.get");
    let entries = snapshot["entries"].as_array().unwrap();
    let tail = rpc.call("sessions.get", json!({"sessionId": session_id, "limit": 2})).await.unwrap();
    assert_eq!(tail["entries"], json!(entries[entries.len()-2..]));
    assert_eq!(tail["hasEarlier"], true);
    let first = &tail["entries"][0]["id"];
    let page = rpc.call("sessions.history", json!({"sessionId":session_id,"before": first,"limit": 3})).await.unwrap();
    assert_eq!(page["entries"], json!(entries[entries.len()-5..entries.len()-2]));
    let resumed = rpc.call("sessions.get", json!({"sessionId": session_id, "limit": 2, "after": first})).await.unwrap();
    assert_eq!(&resumed["resumedAfter"], first);
    assert_eq!(resumed["entries"], json!(entries[entries.len()-1..]));
    assert!(rpc.call("sessions.history", json!({"sessionId":session_id,"before":first,"limit":0})).await.is_err());
    let has_compaction = snapshot["entries"]
        .as_array()
        .is_some_and(|entries| entries.iter().any(|e| e["kind"] == "compaction"));
    assert!(has_compaction, "expected a compaction entry after chat.compact");
    assert!(Path::new(&note_path).is_file());
    assert!(mock_state.requests.lock().unwrap().len() >= 7);
}

#[tokio::test]
async fn bulk_pins_archives_and_deletes_many_chats_e2e() {
    let host = HostProcess::spawn();
    let cookie = host.auth_cookie().await;
    let mut rpc = RpcSession::new(WsClient::connect(host.port, &cookie).await);
    let mut ids = Vec::new();
    for _ in 0..3 {
        let chat = rpc.call("sessions.create", json!({})).await.expect("sessions.create");
        ids.push(chat["id"].as_str().unwrap().to_owned());
    }
    let listed = |list: &Value, id: &str| list.as_array().unwrap().iter().find(|chat| chat["id"] == id).cloned();

    // A chat named twice is done once.
    let pinned = rpc.call("sessions.bulk", json!({ "action": "pin", "sessionIds": [&ids[0], &ids[1], &ids[2], &ids[0]] })).await.expect("bulk pin");
    assert_eq!(pinned, json!({ "done": 3, "failed": [] }));
    let archived = rpc.call("sessions.bulk", json!({ "action": "archive", "sessionIds": [&ids[0], &ids[1]] })).await.expect("bulk archive");
    assert_eq!(archived["done"], 2);
    let list = rpc.call("sessions.list", json!({})).await.unwrap();
    for id in &ids {
        assert_eq!(listed(&list, id).unwrap()["pinned"], true);
    }
    assert_eq!(listed(&list, &ids[0]).unwrap()["archived"], true);
    assert_eq!(listed(&list, &ids[2]).unwrap()["archived"], false);

    // One that cannot be done is reported and does not stop the others; an id that is not a chat's never reaches the disk.
    let deleted = rpc.call("sessions.bulk", json!({ "action": "delete", "sessionIds": [&ids[0], "../outside", &ids[1]] })).await.expect("bulk delete");
    assert_eq!(deleted["done"], 2);
    assert_eq!(deleted["failed"].as_array().unwrap().len(), 1);
    assert_eq!(deleted["failed"][0]["sessionId"], "../outside");
    let list = rpc.call("sessions.list", json!({})).await.unwrap();
    assert!(listed(&list, &ids[0]).is_none() && listed(&list, &ids[1]).is_none());
    assert!(listed(&list, &ids[2]).is_some());
    let restored = rpc.call("sessions.bulk", json!({ "action": "unpin", "sessionIds": [&ids[2], &ids[0]] })).await.expect("bulk unpin");
    assert_eq!(restored["done"], 1);
    assert_eq!(restored["failed"][0]["sessionId"], ids[0]);

    // An unknown action or an empty list is refused as a whole.
    assert!(rpc.call("sessions.bulk", json!({ "action": "rename", "sessionIds": [&ids[2]] })).await.is_err());
    assert!(rpc.call("sessions.bulk", json!({ "action": "archive", "sessionIds": [] })).await.is_err());
}

#[tokio::test]
async fn prefs_font_sizes_and_families_e2e() {
    let host = HostProcess::spawn();
    let cookie = host.auth_cookie().await;
    let mut rpc = RpcSession::new(WsClient::connect(host.port, &cookie).await);

    // Full integer bounds: uiFontSize 11..=20, codeFontSize 10..=24.
    let updated = rpc
        .call("prefs.set", json!({ "uiFontSize": 20, "codeFontSize": 10, "uiFont": "DengXian", "codeFont": "Consolas" }))
        .await
        .expect("prefs.set valid bounds");
    assert_eq!(updated["uiFontSize"].as_i64(), Some(20));
    assert_eq!(updated["codeFontSize"].as_i64(), Some(10));
    assert_eq!(updated["uiFont"], "DengXian");
    assert_eq!(updated["codeFont"], "Consolas");
    let (event, data) = rpc.next_event(Duration::from_secs(5)).await;
    assert_eq!(event, "prefs.changed");
    assert_eq!(data["uiFontSize"].as_i64(), Some(20));
    assert_eq!(data["codeFontSize"].as_i64(), Some(10));

    // Legacy integral JSON floats (e.g. 15.0 / 24.0) are accepted and normalized to integers.
    let from_float = rpc
        .call("prefs.set", json!({ "uiFontSize": 11.0, "codeFontSize": 24.0 }))
        .await
        .expect("prefs.set integral floats");
    assert_eq!(from_float["uiFontSize"].as_i64(), Some(11));
    assert_eq!(from_float["codeFontSize"].as_i64(), Some(24));
    let fetched = rpc.call("prefs.get", Value::Null).await.expect("prefs.get");
    assert_eq!(fetched["uiFontSize"].as_i64(), Some(11));
    assert_eq!(fetched["codeFontSize"].as_i64(), Some(24));

    // Fractional or out-of-range sizes are rejected with `invalid-request`.
    for bad in [
        json!({ "uiFontSize": 10 }),
        json!({ "uiFontSize": 21 }),
        json!({ "uiFontSize": 15.5 }),
        json!({ "codeFontSize": 9 }),
        json!({ "codeFontSize": 25 }),
        json!({ "codeFontSize": 13.5 }),
    ] {
        let err = rpc.call("prefs.set", bad.clone()).await.expect_err(&format!("expected failure for {bad}"));
        assert_eq!(err.code, "invalid-request", "bad payload: {bad}");
    }
}
