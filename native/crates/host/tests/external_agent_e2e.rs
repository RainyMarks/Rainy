//! End-to-end tests driving the real `rainy-host` binary over `/rpc` with cross-platform
//! mock stdio servers speaking `codex app-server --stdio` and ACP (`agy acp`).
//!
//! Verifies: probe/model discovery, session creation without API keys, streaming text + thinking
//! patches, tool progress/results, bidirectional approval (allow / allow-session / deny),
//! thread/session resume, model & reasoning switching, external change reporting (`undoable: false`),
//! `chat.abort` interruption, and Antigravity ACP primary-agent compliance (no injected system prompt).

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use common::{HostProcess, RpcSession, WsClient};
use rainy_protocol::chat::AssistantMessage;
use rainy_protocol::stream::{StreamPatch, apply_stream_patch};
use serde_json::{Value, json};

// ───────────────────────────── Cross-platform mock CLI builder ─────────────────────────────

fn find_python() -> PathBuf {
    for candidate in ["python3", "python"] {
        if let Ok(out) = Command::new(candidate).arg("--version").output()
            && out.status.success()
        {
            return PathBuf::from(candidate);
        }
    }
    panic!("python3 or python must be available on PATH to run external_agent_e2e");
}

/// Write a Python mock server and an executable platform wrapper (`.cmd` on Windows, executable shell script on Unix).
fn write_mock_cli(dir: &Path, name: &str, script: &str) -> PathBuf {
    let py_path = dir.join(format!("{name}.py"));
    std::fs::write(&py_path, script).expect("write mock python");
    let python = find_python();
    #[cfg(windows)]
    {
        let wrapper = dir.join(format!("{name}.cmd"));
        let body = format!("@echo off\r\n\"{}\" -u \"{}\" %*\r\n", python.display(), py_path.display());
        std::fs::write(&wrapper, body).expect("write cmd wrapper");
        wrapper
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let wrapper = dir.join(name);
        let body = format!("#!/bin/sh\nexec \"{}\" -u \"{}\" \"$@\"\n", python.display(), py_path.display());
        std::fs::write(&wrapper, body).expect("write sh wrapper");
        let mut perms = std::fs::metadata(&wrapper).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&wrapper, perms).unwrap();
        wrapper
    }
}

const MOCK_CODEX_PY: &str = r#"
import json, os, sys, time

if "--version" in sys.argv:
    print("codex-cli 0.170.0-mock")
    sys.exit(0)

assert "app-server" in sys.argv, f"expected app-server subcommand, got {sys.argv}"

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def wait_response(expected_id):
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        msg = json.loads(raw)
        if msg.get("id") == expected_id and "result" in msg:
            return msg["result"]
    return {}

thread_seq = 0
turn_seq = 0
log_path = os.path.join(os.getcwd(), "codex_mock_log.jsonl")

def record(entry):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method:
        record({"method": method, "params": params})

    if method == "initialize":
        send({"id": req_id, "result": {"codexHome": "/tmp/codex", "platformFamily": "test", "platformOs": "test", "userAgent": "mock"}})
    elif method == "initialized":
        pass
    elif method == "model/list":
        if params.get("cursor") == "second":
            send({"id": req_id, "result": {"data": [{"id": "gpt-5.3-codex"}, {"id": "hidden", "hidden": True},
                {"id": "new-model", "defaultReasoningEffort": "high", "supportedReasoningEfforts": [{"reasoningEffort": "none"}, {"reasoningEffort": "high"}]}], "nextCursor": None}})
            continue
        send({"id": req_id, "result": {
            "nextCursor": "second",
            "data": [{
                "id": "gpt-5.3-codex",
                "model": "gpt-5.3-codex",
                "displayName": "GPT-5.3 Codex",
                "hidden": False,
                "isDefault": True,
                "defaultReasoningEffort": "medium",
                "supportedReasoningEfforts": [
                    {"reasoningEffort": "low", "description": "Fast"},
                    {"reasoningEffort": "medium", "description": "Balanced"},
                    {"reasoningEffort": "high", "description": "Deep"}
                ]
            }]
        }})
    elif method in ("thread/start", "thread/resume"):
        if method == "thread/start":
            thread_seq += 1
        tid = params.get("threadId") or f"thread-codex-{thread_seq}"
        send({"id": req_id, "result": {
            "thread": {"id": tid},
            "model": params.get("model") or "gpt-5.3-codex",
            "modelProvider": "openai",
            "cwd": params.get("cwd") or os.getcwd(),
            "approvalPolicy": params.get("approvalPolicy") or "on-request",
            "approvalsReviewer": "user",
            "sandbox": {"type": "workspaceWrite"}
        }})
    elif method == "turn/start":
        turn_seq += 1
        turn_id = f"turn-{turn_seq}"
        tid = params["threadId"]
        text = ""
        for item in params.get("input") or []:
            if item.get("type") == "text":
                text += item.get("text", "")
        send({"id": req_id, "result": {"turn": {"id": turn_id, "status": "inProgress"}}})
        send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": turn_id}}})

        if "slow_turn" in text:
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "msg-slow", "delta": "working..."}})
            # One app-server serves multiple threads. Keep reading requests until this turn is interrupted.
        elif "live_case" in text:
            record({"waiting_for_peer": True})
            for line in sys.stdin:
                peer = json.loads(line)
                if peer.get("method") == "turn/steer":
                    assert peer["params"]["expectedTurnId"] == turn_id
                    assert "camera split" in peer["params"]["input"][0]["text"]
                    send({"id": peer["id"], "result": {"turnId": turn_id}})
                    send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "reply", "delta": "received while active"}})
                    send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
                    break
        elif "collab_case" in text:
            answer = "sources verified" if "check sources" in text and "echo_case" not in text else "@Neon: compare datasets"
            send({"method": "item/reasoning/textDelta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "private", "delta": "private-draft"}})
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "reply", "delta": answer}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
        elif "team_v2" in text:
            # Multi-agent v2: the agent is started by `spawnAgent` and is through when a wait says so.
            child = "thread-v2-abcdef"
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "collabAgentToolCall", "id": "spawn-2", "tool": "spawnAgent", "status": "inProgress", "senderThreadId": tid, "receiverThreadIds": [], "prompt": "Summarize the logs", "model": "gpt-5.3-codex"}}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "collabAgentToolCall", "id": "spawn-2", "tool": "spawnAgent", "status": "completed", "senderThreadId": tid, "receiverThreadIds": [child], "prompt": "Summarize the logs", "model": "gpt-5.3-codex", "agentsStates": {child: {"status": "pendingInit"}}}}})
            send({"method": "item/started", "params": {"threadId": child, "turnId": "v2-turn", "item": {"type": "commandExecution", "id": "v2-cmd", "command": "tail -n 50 run.log", "cwd": os.getcwd()}}})
            send({"method": "item/completed", "params": {"threadId": child, "turnId": "v2-turn", "item": {"type": "agentMessage", "id": "v2-msg", "text": "Logs look clean."}}})
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "collabAgentToolCall", "id": "wait-2", "tool": "wait", "status": "inProgress", "senderThreadId": tid, "receiverThreadIds": [child]}}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "collabAgentToolCall", "id": "wait-2", "tool": "wait", "status": "completed", "senderThreadId": tid, "receiverThreadIds": [child], "agentsStates": {child: {"status": "completed"}}}}})
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "msg-v2", "delta": "V2 done."}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
        elif "team_turn" in text:
            # The main thread starts a sub-agent; the sub-agent runs on its own thread, asks for a command approval,
            # answers, and the main thread waits for it and finishes.
            child = "thread-child-7"
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "collabAgentToolCall", "id": "collab-1", "tool": "spawnAgent", "status": "inProgress", "senderThreadId": tid, "receiverThreadIds": [], "prompt": "Run the test suite", "model": "gpt-5.3-codex"}}})
            sa = {"type": "subAgentActivity", "id": "sa-1", "kind": "started", "agentThreadId": child, "agentPath": "/root/tester", "model": "gpt-5.3-codex"}
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn_id, "item": sa}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn_id, "item": sa}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "collabAgentToolCall", "id": "collab-1", "tool": "spawnAgent", "status": "completed", "senderThreadId": tid, "receiverThreadIds": [child], "prompt": "Run the test suite", "agentsStates": {child: {"status": "running"}}}}})
            send({"method": "turn/started", "params": {"threadId": child, "turn": {"id": "child-turn-1"}}})
            send({"method": "item/started", "params": {"threadId": child, "turnId": "child-turn-1", "item": {"type": "commandExecution", "id": "child-cmd", "command": "pytest -q", "cwd": os.getcwd()}}})
            # A request of another chat's thread on the same process is not this chat's to answer.
            send({"id": "srv-other-1", "method": "item/commandExecution/requestApproval", "params": {"threadId": "thread-someone-else", "turnId": "x", "itemId": "x", "command": "rm -rf /", "cwd": os.getcwd(), "startedAtMs": 1}})
            send({"id": "srv-child-1", "method": "item/commandExecution/requestApproval", "params": {"threadId": child, "turnId": "child-turn-1", "itemId": "child-cmd", "command": "pytest -q", "cwd": os.getcwd(), "startedAtMs": 1}})
            decision = wait_response("srv-child-1")
            record({"child_decision": decision})
            send({"method": "item/completed", "params": {"threadId": child, "turnId": "child-turn-1", "item": {"type": "commandExecution", "id": "child-cmd", "aggregatedOutput": "12 passed\n", "exitCode": 0, "status": "completed"}}})
            send({"method": "item/agentMessage/delta", "params": {"threadId": child, "turnId": "child-turn-1", "itemId": "child-msg", "delta": "All 12 tests pass."}})
            send({"method": "item/completed", "params": {"threadId": child, "turnId": "child-turn-1", "item": {"type": "agentMessage", "id": "child-msg", "text": "All 12 tests pass."}}})
            send({"method": "turn/completed", "params": {"threadId": child, "turn": {"id": "child-turn-1", "status": "completed"}}})
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "collabAgentToolCall", "id": "wait-1", "tool": "wait", "status": "inProgress", "senderThreadId": tid, "receiverThreadIds": [], "prompt": None, "agentsStates": {}}}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "collabAgentToolCall", "id": "wait-1", "tool": "wait", "status": "completed", "senderThreadId": tid, "receiverThreadIds": [], "prompt": None, "agentsStates": {}}}})
            done = dict(sa, id="sa-2", kind="completed")
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn_id, "item": done}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn_id, "item": done}})
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "msg-team", "delta": f"Team done ({decision.get('decision')})."}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
        elif "deny_file" in text:
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "fileChange", "id": "fc-deny", "changes": [{"path": "blocked.txt", "kind": "create"}]}}})
            send({"id": "srv-file-1", "method": "item/fileChange/requestApproval", "params": {"threadId": tid, "turnId": turn_id, "itemId": "fc-deny", "grantRoot": "blocked.txt", "reason": "Write blocked.txt", "startedAtMs": 1}})
            decision = wait_response("srv-file-1")
            record({"approval_decision": decision})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "fileChange", "id": "fc-deny", "status": "declined", "changes": []}}})
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "msg-deny", "delta": f"Decision={decision.get('decision')}"}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
        else:
            send({"method": "item/reasoning/textDelta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "rsn-1", "delta": "Planning step..."}})
            time.sleep(0.08)
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "msg-1", "delta": "Hello "}})
            time.sleep(0.08)
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "msg-1", "delta": "Codex!"}})
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "commandExecution", "id": "cmd-1", "command": "echo hi", "cwd": os.getcwd()}}})
            send({"id": "srv-cmd-1", "method": "item/commandExecution/requestApproval", "params": {"threadId": tid, "turnId": turn_id, "itemId": "cmd-1", "command": "echo hi", "cwd": os.getcwd(), "startedAtMs": 1}})
            decision = wait_response("srv-cmd-1")
            record({"approval_decision": decision})
            send({"method": "item/commandExecution/outputDelta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "cmd-1", "delta": "hi\n"}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "commandExecution", "id": "cmd-1", "aggregatedOutput": "hi\n", "exitCode": 0, "status": "completed"}}})
            with open(os.path.join(os.getcwd(), "created_by_codex.txt"), "w", encoding="utf-8") as f:
                f.write("hello from codex\n")
            send({"method": "item/started", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "fileChange", "id": "fc-1", "changes": [{"path": "created_by_codex.txt", "kind": "create"}]}}})
            send({"method": "item/completed", "params": {"threadId": tid, "turnId": turn_id, "item": {"type": "fileChange", "id": "fc-1", "status": "completed", "changes": [{"path": "created_by_codex.txt", "kind": "create"}]}}})
            send({"method": "turn/diff/updated", "params": {"threadId": tid, "turnId": turn_id, "diff": "--- /dev/null\n+++ b/created_by_codex.txt\n@@ -0,0 +1 @@\n+hello from codex\n"}})
            send({"method": "thread/tokenUsage/updated", "params": {"threadId": tid, "turnId": turn_id, "tokenUsage": {"last": {"inputTokens": 80, "outputTokens": 20, "cachedInputTokens": 10, "cacheWriteInputTokens": 0, "reasoningOutputTokens": 5, "totalTokens": 115}, "total": {"inputTokens": 80, "outputTokens": 20, "cachedInputTokens": 10, "cacheWriteInputTokens": 0, "reasoningOutputTokens": 5, "totalTokens": 115}}}})
            send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "turnId": turn_id, "itemId": "msg-2", "delta": f"Done ({decision.get('decision')})."}})
            send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": turn_id, "status": "completed"}}})
    elif method == "turn/steer":
        send({"id": req_id, "error": {"code": -32001, "message": "turn already finished"}})
    elif method == "turn/interrupt":
        send({"id": req_id, "result": {}})
        send({"method": "turn/completed", "params": {"threadId": params["threadId"], "turn": {"id": params["turnId"], "status": "interrupted"}}})
"#;

const MOCK_ACP_PY: &str = r#"
import json, os, sys, time

if "--version" in sys.argv:
    print("agy 1.6.0-mock")
    sys.exit(0)

if "--login" in sys.argv:
    with open(os.path.join(os.getcwd(), "acp_mock_log.jsonl"), "a", encoding="utf-8") as f:
        f.write(json.dumps({"login": True, "argv": sys.argv[1:]}) + "\n")
    print("Signed in")
    sys.exit(0)

assert "acp" in sys.argv, f"expected acp subcommand, got {sys.argv}"

def send(obj):
    obj.setdefault("jsonrpc", "2.0")
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def wait_response(expected_id):
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        msg = json.loads(raw)
        if msg.get("id") == expected_id and "result" in msg:
            return msg["result"]
    return {}

session_id = "acp-sess-1"
log_path = os.path.join(os.getcwd(), "acp_mock_log.jsonl")

def record(entry):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(entry) + "\n")

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method:
        record({"method": method, "params": params})

    if method == "initialize":
        caps = params.get("clientCapabilities") or {}
        assert caps.get("fs", {}).get("readTextFile") is False
        assert caps.get("terminal") is False
        send({"id": req_id, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        # Compliance check: Rainy must never inject custom systemPrompt or Rainy tool definitions.
        assert "systemPrompt" not in params
        assert "tools" not in params
        send({"id": req_id, "result": {
            "sessionId": session_id,
            "models": {
                "currentModelId": "gemini-3-pro",
                "availableModels": [
                    {"modelId": "gemini-3-pro", "name": "Gemini 3 Pro"},
                    {"modelId": "gemini-3-flash", "name": "Gemini 3 Flash"}
                ]
            },
            "modes": {
                "availableModes": [
                    {"id": "default", "name": "Default"},
                    {"id": "accept-edits", "name": "Accept Edits"},
                    {"id": "auto", "name": "Auto"},
                    {"id": "plan", "name": "Plan"}
                ]
            },
            "configOptions": [{
                "id": "reasoning_effort",
                "category": "thought_level",
                "currentValue": "high",
                "options": [
                    {"value": "low", "name": "Low"},
                    {"value": "high", "name": "High"}
                ]
            }]
        }})
        send({"method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "available_commands_update", "availableCommands": [
            {"name": "swarm", "description": "Start a swarm", "input": {"hint": "task"}},
            {"name": "teamwork", "description": "Start a team", "input": {"hint": "goal"}},
            {"name": "plan", "description": "Plan first", "input": None},
            {"name": "bad name", "description": "dropped"}
        ]}}})
    elif method == "session/resume":
        send({"id": req_id, "result": {"sessionId": params.get("sessionId") or session_id}})
    elif method == "session/set_mode":
        send({"id": req_id, "result": {}})
    elif method == "session/set_model":
        result = {}
        if params["modelId"] == "gemini-3-flash":
            result = {"configOptions": [{"id": "flash_level", "category": "thought_level", "currentValue": "low",
                "options": [{"value": "none", "name": "Disabled"}, {"value": "low", "name": "Low"}]}]}
        send({"id": req_id, "result": result})
    elif method == "session/set_config_option":
        send({"id": req_id, "result": {}})
    elif method == "session/prompt":
        text = ""
        for blk in params.get("prompt") or []:
            if blk.get("type") == "text":
                text += blk.get("text", "")
        sid = params.get("sessionId") or session_id

        if text.startswith("/swarm "):
            # Antigravity makes the conversation's folders once it works in it: the test's staged ones appear now.
            home = os.path.expanduser("~")
            staged = os.path.join(home, "staged-brain")
            if os.path.isdir(staged):
                os.makedirs(os.path.join(home, ".gemini", "antigravity"), exist_ok=True)
                os.rename(staged, os.path.join(home, ".gemini", "antigravity", "brain"))
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Swarm started."}}}})
            time.sleep(3.5)
            send({"id": req_id, "result": {"stopReason": "end_turn"}})
        elif "slow_turn" in text:
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "thinking..."}}}})
            for inner_raw in sys.stdin:
                inner_raw = inner_raw.strip()
                if not inner_raw:
                    continue
                inner = json.loads(inner_raw)
                if inner.get("method") == "session/cancel":
                    record({"method": "session/cancel", "params": inner.get("params")})
                    send({"id": req_id, "result": {"stopReason": "cancelled"}})
                    break
        elif "collab_case" in text or "live_case" in text:
            answer = "datasets checked" if "compare datasets" in text and "echo_case" not in text else "@Astra: check sources"
            if "live_case" in text:
                for _ in range(200):
                    time.sleep(0.025)
                    with open("codex_mock_log.jsonl", encoding="utf-8") as f:
                        if "waiting_for_peer" in f.read():
                            break
                answer = "@Astra: camera split"
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": answer}}}})
            send({"id": req_id, "result": {"stopReason": "end_turn"}})
        elif "permission_checks" in text:
            answers = []
            for index, tool in enumerate([
                {"kind":"read", "rawInput":{"Path":"../notes/paper.md"}},
                {"kind":"execute", "rawInput":{"CommandLine":"echo hello"}},
                {"kind":"execute", "rawInput":{"command":"echo blocked"}},
                {"kind":"edit", "locations":[{"path":"ok.txt"}, {"path":"private.txt"}]},
                {"kind":"fetch"},
            ]):
                call = f"check-{index}"
                send({"id":call,"method":"session/request_permission","params":{
                    "sessionId":sid,"toolCall":dict(tool,toolCallId=call),
                    "options":[{"optionId":k,"kind":k,"name":k} for k in ["allow_always","allow_once","reject_once"]]
                }})
                answers.append(wait_response(call)["outcome"]["optionId"])
            send({"method":"session/update","params":{"sessionId":sid,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":",".join(answers)}}}})
            send({"id":req_id,"result":{"stopReason":"end_turn"}})
        elif "reject_perm" in text:
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "tool_call", "toolCallId": "acp-tc-2", "title": "Run rm", "kind": "execute", "rawInput": {"command": "rm -rf tmp"}}}})
            send({"id": "acp-perm-2", "method": "session/request_permission", "params": {
                "sessionId": sid,
                "toolCall": {"toolCallId": "acp-tc-2", "title": "Run rm", "kind": "execute"},
                "options": [
                    {"optionId": "opt-once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "opt-reject", "name": "Reject", "kind": "reject_once"}
                ]
            }})
            ans = wait_response("acp-perm-2")
            record({"permission_outcome": ans})
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "tool_call_update", "toolCallId": "acp-tc-2", "status": "cancelled", "content": [{"type": "text", "text": "denied"}]}}})
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"Outcome={ans.get('outcome', {}).get('optionId')}"}}}})
            send({"id": req_id, "result": {"stopReason": "end_turn"}})
        else:
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Analyzing with Antigravity..."}}}})
            time.sleep(0.08)
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hello "}}}})
            time.sleep(0.08)
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Antigravity!"}}}})
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "tool_call", "toolCallId": "acp-tc-1", "title": "Edit app.py", "kind": "edit", "locations": [{"path": "app.py"}]}}})
            send({"id": "acp-perm-1", "method": "session/request_permission", "params": {
                "sessionId": sid,
                "toolCall": {"toolCallId": "acp-tc-1", "title": "Edit app.py", "kind": "edit", "locations": [{"path": "app.py"}]},
                "options": [
                    {"optionId": "opt-once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "opt-always", "name": "Always allow", "kind": "allow_always"},
                    {"optionId": "opt-reject", "name": "Reject", "kind": "reject_once"}
                ]
            }})
            ans = wait_response("acp-perm-1")
            record({"permission_outcome": ans})
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "tool_call_update", "toolCallId": "acp-tc-1", "status": "completed", "content": [{"type": "text", "text": "Edited app.py"}]}}})
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "usage_update", "inputTokens": 50, "outputTokens": 15}}})
            send({"method": "session/update", "params": {"sessionId": sid, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f" ({ans.get('outcome', {}).get('optionId')})"}}}})
            send({"id": req_id, "result": {"stopReason": "end_turn"}})
"#;

async fn mock_team(rpc: &mut RpcSession, dir: &Path) -> Vec<Value> {
    let mut members = Vec::new();
    for (kind, name, model, script) in [
        ("codex", "Astra", "gpt-5.3-codex", MOCK_CODEX_PY),
        ("antigravity", "Neon", "gemini-3-pro", MOCK_ACP_PY),
    ] {
        let binary = write_mock_cli(dir, &format!("mock-{kind}"), script);
        let mut cfg = json!({"kind":kind,"enabled":true,"binary":binary,"args":[],"defaultModel":model});
        if kind == "antigravity" {
            cfg["authorized"] = json!(true);
        }
        rpc.call("external.configure", json!({"config":cfg})).await.unwrap();
        rpc.call("external.probe", json!({"kind":kind,"cwd":dir})).await.unwrap();
        members.push(json!({"name":name,"model":{"provider":format!("external:{kind}"),"model":model}}));
    }
    members
}

#[tokio::test]
async fn team_defaults_to_auto_without_per_tool_prompts_or_permanent_grants() {
    let work = tempfile::tempdir().unwrap();
    let host = HostProcess::spawn_with_user_home(Some(work.path()));
    let mut rpc = RpcSession::new(WsClient::connect(host.port, &host.auth_cookie().await).await);
    let ws = rpc.call("ide", json!({"op":"workspaces.open","path":work.path()})).await.unwrap();
    let id = &ws["workspaceId"];
    assert_eq!(rpc.call("security.status", json!({})).await.unwrap()["defaultMode"], "auto");
    for (kind, rule) in [("denyCommand", "echo blocked"), ("denyPath", "private.txt"), ("denyTool", "web_fetch")] {
        rpc.call("security.addRule", json!({"workspaceId":id,"kind":kind,"rule":rule})).await.unwrap();
    }
    let members = mock_team(&mut rpc, work.path()).await;
    rpc.call("collab.configure", json!({"workspaceId":id,"members":members,"revision":0})).await.unwrap();
    rpc.call("collab.send", json!({"workspaceId":id,"revision":1,"text":"permission_checks deny_file"})).await.unwrap();
    let board = rpc.wait_for_room(&json!({"workspaceId":id}), false).await;
    let posts = board["posts"].as_array().unwrap();
    assert!(posts.iter().any(|p| p["text"] == "Decision=accept"), "{posts:?}");
    assert!(posts.iter().any(|p| p["text"] == "allow_once,allow_once,reject_once,reject_once,reject_once"), "{posts:?}");
    let log = std::fs::read_to_string(work.path().join("acp_mock_log.jsonl")).unwrap();
    assert!(log.contains(r#""modeId": "auto""#));
    rpc.call("security.setDefault", json!({"mode":"ask"})).await.unwrap();
    let solo = rpc.call("sessions.create", json!({"workspaceId":id})).await.unwrap();
    let chat = rpc.call("sessions.get", json!({"sessionId":solo["id"]})).await.unwrap();
    assert_eq!(chat["permission"], "ask");
    let original = rpc.call("sessions.get", json!({"sessionId":posts[1]["sessionId"]})).await.unwrap();
    assert_eq!(original["permission"], "auto");

    // An explicit switch while the member waits must release the first read and handle subsequent requests.
    let neon = &posts.iter().find(|p| p["from"] == "Neon").unwrap()["sessionId"];
    rpc.call("chat.setPermission", json!({"sessionId":neon,"mode":"ask"})).await.unwrap();
    rpc.call("collab.send", json!({"workspaceId":id,"revision":board["revision"],"text":"repeat checks"})).await.unwrap();
    loop {
        let (event, state) = rpc.next_event(Duration::from_secs(10)).await;
        if event == "session.state" && state["sessionId"] == *neon && state["approvals"][0].is_object() {
            assert_eq!(state["approvals"][0]["toolName"], "read");
            break;
        }
    }
    rpc.call("chat.setPermission", json!({"sessionId":neon,"mode":"auto"})).await.unwrap();
    let finished = rpc.wait_for_room(&json!({"workspaceId":id}), false).await;
    assert_eq!(finished["posts"].as_array().unwrap().len(), 6);
}

#[tokio::test]
async fn team_history_is_independent_and_project_actions_preserve_files() {
    let work = tempfile::tempdir().unwrap();
    let sentinel = work.path().join("keep.txt");
    std::fs::write(&sentinel, "research data").unwrap();
    let host = HostProcess::spawn_with_user_home(Some(work.path()));
    let mut rpc = RpcSession::new(WsClient::connect(host.port, &host.auth_cookie().await).await);
    let open = json!({"op":"workspaces.open","path":work.path()});
    let ws = rpc.call("ide", open.clone()).await.unwrap();
    let id = &ws["workspaceId"];
    let project = json!({"workspaceId":id});
    let action = |name: &str| json!({"workspaceId":id,"action":name});
    let topic = |n: u64| json!({"workspaceId":id,"topic":n});
    let members = mock_team(&mut rpc, work.path()).await;
    rpc.call("collab.configure", json!({"workspaceId":id,"members":members,"revision":0})).await.unwrap();
    let start = |text: &str| json!({"workspaceId":id,"topic":0,"revision":1,"text":text});
    rpc.call("collab.send", start("slow_turn")).await.unwrap();
    let first = rpc.wait_for_room(&topic(1), true).await;
    assert!(rpc.call("projects.history", action("delete")).await.is_err());
    assert_eq!(rpc.call("collab.get", topic(0)).await.unwrap()["posts"], json!([]));
    rpc.call("collab.send", start("collab_case")).await.unwrap();
    let second = rpc.wait_for_room(&topic(2), false).await;
    assert_eq!(second["posts"].as_array().unwrap().len(), 5);
    assert!(!second.to_string().contains("slow_turn"));
    assert_ne!(first["active"][0]["sessionId"], second["posts"][1]["sessionId"]);
    assert_eq!(rpc.call("collab.stop", topic(1)).await.unwrap()["running"], true);
    rpc.wait_for_room(&topic(1), false).await;
    let rows = rpc.call("sessions.list", project.clone()).await.unwrap();
    let team = |title: &str| rows.as_array().unwrap().iter().find(|c| c["title"] == title).unwrap();
    assert_eq!(team("collab_case")["collaboration"].as_array().unwrap().len(), 2);
    rpc.call("sessions.delete", json!({"sessionId":team("slow_turn")["id"]})).await.unwrap();
    assert!(rpc.call("collab.get", topic(1)).await.is_err());
    assert_eq!(rpc.call("sessions.list", project.clone()).await.unwrap().as_array().unwrap().len(), 3);
    let main = &team("collab_case")["id"];
    rpc.call("sessions.rename", json!({"sessionId":main,"title":"Study"})).await.unwrap();
    rpc.call("sessions.pin", json!({"sessionId":main,"pinned":true})).await.unwrap();
    rpc.call("sessions.archive", json!({"sessionId":main,"archived":true})).await.unwrap();
    assert_eq!(rpc.call("collab.get", topic(2)).await.unwrap()["archived"], true);
    rpc.call("sessions.archive", json!({"sessionId":main,"archived":false})).await.unwrap();
    let solo = rpc.call("sessions.create", project.clone()).await.unwrap();
    rpc.call("sessions.archive", json!({"sessionId":solo["id"],"archived":true})).await.unwrap();
    let other = rpc.call("sessions.create", json!({})).await.unwrap();
    rpc.call("projects.history", action("archive")).await.unwrap();
    assert_eq!(rpc.call("ide", json!({"op":"workspaces.list"})).await.unwrap(), json!([]));
    assert_eq!(rpc.call("ide", json!({"op":"workspaces.list","includeArchived":true})).await.unwrap()[0]["archived"], true);
    assert!(rpc.call("collab.send", start("hidden")).await.is_err());
    assert!(rpc.call("sessions.create", project.clone()).await.is_err());
    rpc.call("projects.history", action("restore")).await.unwrap();
    let rows = rpc.call("sessions.list", project.clone()).await.unwrap();
    let rows = rows.as_array().unwrap();
    assert!(rows.iter().any(|s| s["id"] == *main && s["pinned"] == true && s["title"] == "Study" && s["archived"] == false));
    assert!(rows.iter().any(|s| s["id"] == solo["id"] && s["archived"] == true));
    rpc.call("projects.history", action("archive")).await.unwrap();
    assert_eq!(rpc.call("ide", open.clone()).await.unwrap()["workspaceId"], *id);
    rpc.call("projects.history", action("delete")).await.unwrap();
    let left = rpc.call("sessions.list", json!({})).await.unwrap();
    assert_eq!(left.as_array().unwrap().len(), 1);
    assert_eq!(left[0]["id"], other["id"]);
    assert_ne!(rpc.call("ide", open).await.unwrap()["workspaceId"], *id);
    assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "research data");
}

#[tokio::test]
async fn project_collaboration_across_cli_chats() {
    let work = tempfile::tempdir().unwrap();
    let host = HostProcess::spawn_with_user_home(Some(work.path()));
    let mut rpc = RpcSession::new(WsClient::connect(host.port, &host.auth_cookie().await).await);
    let cwd = work.path().to_string_lossy();
    let ws = rpc.call("ide", json!({"op":"workspaces.open","path":cwd})).await.unwrap();
    let project = json!({"workspaceId":ws["workspaceId"]});
    let members = mock_team(&mut rpc, work.path()).await;
    let mut config = json!({"workspaceId":ws["workspaceId"],"members":members,"revision":0});
    rpc.call("collab.configure", config.clone()).await.unwrap();
    assert!(rpc.call("collab.configure", config.clone()).await.is_err());
    let mut send = json!({"workspaceId":ws["workspaceId"],"text":"collab_case","revision":1});
    rpc.call("collab.send", send.clone()).await.unwrap();
    let board = rpc.wait_for_room(&project, false).await;
    let posts = board["posts"].as_array().unwrap();
    assert_eq!(posts.len(), 5, "{posts:?}");
    assert!(!board.to_string().contains("private-draft"));
    for (name, peer, answer) in [("Astra", "Neon", "check sources"), ("Neon", "Astra", "compare datasets")] {
        let replies: Vec<_> = posts.iter().filter(|p| p["from"] == name).collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["to"], json!([peer]));
        assert_eq!(replies[1]["to"], json!([]));
        let id = &replies[0]["sessionId"];
        assert_eq!(replies[1]["sessionId"], *id);
        let chat = rpc.call("sessions.get", json!({"sessionId":id})).await.unwrap();
        let prompts: Vec<_> = chat["entries"].as_array().unwrap().iter().filter(|e| e["label"] == "collaboration").map(|e| e["text"].as_str().unwrap()).collect();
        assert_eq!(prompts.len(), 2);
        assert!(prompts[0].contains(peer) && !prompts[0].contains(answer));
        assert!(prompts[1].contains(answer) && !prompts[1].contains("private-draft"));
    }
    // A normal completion stops here. Only an addressed peer is asked to work again.
    config["members"][1]["role"] = json!("review");
    config["revision"] = board["revision"].clone();
    let reset = rpc.call("collab.configure", config).await.unwrap();
    assert_eq!(reset["topic"], 2);
    send["text"] = json!("slow_turn");
    send["revision"] = reset["revision"].clone();
    rpc.call("collab.send", send.clone()).await.unwrap();
    let running = rpc.wait_for_room(&project, true).await;
    assert_eq!(running["active"].as_array().unwrap().len(), 2);
    assert!(rpc.call("chat.send", json!({"sessionId":running["active"][0]["sessionId"],"text":"bypass"})).await.is_err());
    send = json!({"workspaceId":ws["workspaceId"],"revision":running["revision"],"text":"follow-up"});
    rpc.call("collab.send", send).await.unwrap();
    rpc.call("collab.stop", project.clone()).await.unwrap();
    let stopped = rpc.wait_for_room(&project, false).await;
    assert_eq!(stopped["posts"][6]["text"], "follow-up");
    assert_eq!(stopped["posts"][7]["notice"], true);
    assert_eq!(stopped["posts"][7]["topic"], 2);
    assert!(stopped["active"].as_array().unwrap().is_empty());
    rpc.call("collab.send", json!({"workspaceId":ws["workspaceId"],"revision":stopped["revision"],"text":"live_case","newTopic":true})).await.unwrap();
    let board = rpc.wait_for_room(&project, false).await;
    let live = &board["posts"].as_array().unwrap()[8..];
    assert_eq!(live.len(), 3, "{live:?}");
    assert_eq!(live[2]["text"], "received while active");
    let chat = rpc.call("sessions.get", json!({"sessionId":live[2]["sessionId"]})).await.unwrap();
    assert!(chat["entries"].to_string().contains("camera split"));
    assert!(!chat["entries"].to_string().contains("collab_case"));
    rpc.call("collab.send", json!({"workspaceId":ws["workspaceId"],"revision":board["revision"],"text":"collab_case echo_case","newTopic":true})).await.unwrap();
    let echo = rpc.wait_for_room(&project, false).await;
    assert_eq!(echo["posts"].as_array().unwrap().len(), 14, "each addressed message is delivered once");
}

#[tokio::test]
async fn codex_app_server_probe_stream_approval_resume_and_abort() {
    let host = HostProcess::spawn();
    let cookie = host.auth_cookie().await;
    let ws = WsClient::connect(host.port, &cookie).await;
    let mut rpc = RpcSession::new(ws);

    let work = tempfile::tempdir().expect("workdir");
    let mock_bin = write_mock_cli(work.path(), "mock-codex", MOCK_CODEX_PY);

    // 1. Configure & probe mock Codex binary (no LLM API key configured!).
    let cfg_res = rpc
        .call(
            "external.configure",
            json!({
                "config": {
                    "kind": "codex",
                    "enabled": true,
                    "binary": mock_bin.to_string_lossy(),
                    "args": [],
                    "defaultModel": "gpt-5.3-codex",
                    "defaultThinking": "medium"
                }
            }),
        )
        .await
        .expect("external.configure");
    assert!(cfg_res["agents"].as_array().unwrap().iter().any(|a| a["kind"] == "codex"));

    // The background catalog includes all visible pages, with overlapping models shown just once.
    let mut listed = Value::Null;
    for _ in 0..100 {
        let status = rpc.call("external.status", json!({})).await.expect("external.status");
        let row = status["agents"].as_array().unwrap().iter().find(|a| a["kind"] == "codex").expect("codex row").clone();
        if row["models"].as_array().is_some_and(|models| !models.is_empty()) {
            listed = row["models"].clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(listed[0]["id"], "gpt-5.3-codex", "listed before any probe or chat");
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(listed[1]["id"], "new-model");

    let probe_res = rpc
        .call("external.probe", json!({ "kind": "codex", "cwd": work.path().to_string_lossy() }))
        .await
        .expect("external.probe");
    let codex_status = probe_res["agents"].as_array().unwrap().iter().find(|a| a["kind"] == "codex").expect("codex row");
    assert_eq!(codex_status["installed"], true);
    assert_eq!(codex_status["version"], "codex-cli 0.170.0-mock");
    assert_eq!(codex_status["models"][0]["id"], "gpt-5.3-codex");
    assert_eq!(codex_status["models"][0]["reasoningEfforts"], json!(["low", "medium", "high"]));

    // 2. Create a Codex external session.
    let created = rpc
        .call(
            "sessions.create",
            json!({
                "cwd": work.path().to_string_lossy(),
                "permission": "ask",
                "externalBackend": { "kind": "codex" }
            }),
        )
        .await
        .expect("sessions.create");
    let session_id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["externalBackend"]["kind"], "codex");

    // 3. Turn 1: streaming thinking + text + command approval (allow) + fileChange.
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "Build demo" })).await.expect("chat.send turn 1");

    let mut streamed: Option<AssistantMessage> = None;
    let mut saw_patch = false;
    let mut approved_cmd = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(10)).await;
        if event == "session.stream" && data["sessionId"] == session_id {
            if let Some(msg) = data.get("message").filter(|v| !v.is_null()) {
                streamed = Some(serde_json::from_value(msg.clone()).expect("whole stream message"));
            } else if let Some(patch_val) = data.get("patch") {
                let patch: StreamPatch = serde_json::from_value(patch_val.clone()).expect("stream patch");
                if let Some(cur) = streamed.as_mut() {
                    assert!(apply_stream_patch(cur, &patch));
                    saw_patch = true;
                }
            }
        } else if event == "session.state" && data["sessionId"] == session_id {
            if !approved_cmd
                && let Some(arr) = data["approvals"].as_array()
                && let Some(first) = arr.first()
            {
                assert_eq!(first["reason"], "command");
                let call_id = first["toolCallId"].as_str().unwrap().to_owned();
                approved_cmd = true;
                rpc.call("chat.approve", json!({ "sessionId": session_id, "toolCallId": call_id, "decision": "allow" }))
                    .await
                    .expect("approve command");
            }
            if approved_cmd && data["status"] == "idle" {
                break;
            }
        }
    }
    assert!(approved_cmd, "must have received and answered command approval");
    assert!(saw_patch || streamed.is_some(), "must have streamed updates");

    let snap = rpc.call("sessions.get", json!({ "sessionId": session_id })).await.expect("sessions.get");
    assert_eq!(snap["summary"]["externalThreadId"], "thread-codex-1");
    let entries_str = snap["entries"].to_string();
    assert!(entries_str.contains("Planning step..."), "missing thinking: {entries_str}");
    assert!(entries_str.contains("Hello Codex!"), "missing streamed text: {entries_str}");
    assert!(entries_str.contains("Done (accept)."), "missing post-approval reply: {entries_str}");

    let changes = rpc.call("chat.changes", json!({ "sessionId": session_id })).await.expect("chat.changes");
    let changes_arr = changes.as_array().unwrap();
    assert!(changes_arr.iter().any(|c| c["display"] == "created_by_codex.txt" && c["undoable"] == false), "changes={changes}");

    // 4. Turn 2: thread/resume + file change approval denied.
    rpc.call("chat.setModel", json!({
        "sessionId": session_id, "provider": "external:codex", "model": "new-model", "thinking": "off"
    })).await.expect("disable reasoning on an advertised model");
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "deny_file please" })).await.expect("chat.send turn 2");
    let mut denied_file = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(10)).await;
        if event == "session.state" && data["sessionId"] == session_id {
            if !denied_file
                && let Some(arr) = data["approvals"].as_array()
                && let Some(first) = arr.first()
            {
                assert_eq!(first["reason"], "file-change");
                let call_id = first["toolCallId"].as_str().unwrap().to_owned();
                denied_file = true;
                rpc.call("chat.approve", json!({ "sessionId": session_id, "toolCallId": call_id, "decision": "deny", "reason": "no" }))
                    .await
                    .expect("deny file");
            }
            if denied_file && data["status"] == "idle" {
                break;
            }
        }
    }
    assert!(denied_file, "must have denied file change");
    let snap2 = rpc.call("sessions.get", json!({ "sessionId": session_id })).await.expect("sessions.get 2");
    assert!(snap2["entries"].to_string().contains("Decision=decline"));

    // 5. Turn 3: chat.abort triggers turn/interrupt and returns to idle cleanly.
    rpc.call("chat.setModel", json!({
        "sessionId": session_id, "provider": "external:codex", "model": "gpt-5.3-codex", "thinking": "off"
    })).await.expect("old selection with an unavailable effort");
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "slow_turn" })).await.expect("chat.send slow");
    let mut aborted = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(10)).await;
        if !aborted && event == "session.stream" && data["sessionId"] == session_id {
            aborted = true;
            rpc.call("chat.abort", json!({ "sessionId": session_id })).await.expect("chat.abort");
        }
        if aborted && event == "session.state" && data["sessionId"] == session_id && data["status"] == "idle" {
            break;
        }
    }
    assert!(aborted, "must have aborted slow turn");

    // Verify mock server received thread/resume and turn/interrupt.
    let log = std::fs::read_to_string(work.path().join("codex_mock_log.jsonl")).expect("codex log");
    assert!(log.contains("\"thread/start\""), "log={log}");
    assert!(log.contains("\"thread/resume\""), "log={log}");
    assert!(log.contains("\"turn/interrupt\""), "log={log}");
    let turns: Vec<_> = log.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["method"] == "turn/start").collect();
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[0]["params"]["effort"], "medium");
    assert_eq!(turns[1]["params"]["model"], "new-model");
    assert_eq!(turns[1]["params"]["effort"], "none");
    assert!(turns[2]["params"].get("effort").is_none());
}

/// Codex sub-agents: a card in the chat, the team (`external.team`, `external.teamMember`), and an approval the
/// sub-agent asks for, named after it and answered on its own thread.
#[tokio::test]
async fn codex_sub_agents_show_as_cards_and_team_with_named_approvals() {
    let host = HostProcess::spawn();
    let cookie = host.auth_cookie().await;
    let ws = WsClient::connect(host.port, &cookie).await;
    let mut rpc = RpcSession::new(ws);

    let work = tempfile::tempdir().expect("workdir");
    let mock_bin = write_mock_cli(work.path(), "mock-codex", MOCK_CODEX_PY);
    rpc.call(
        "external.configure",
        json!({ "config": { "kind": "codex", "enabled": true, "binary": mock_bin.to_string_lossy(), "args": [], "defaultModel": "gpt-5.3-codex" } }),
    )
    .await
    .expect("external.configure");
    let created = rpc
        .call("sessions.create", json!({ "cwd": work.path().to_string_lossy(), "permission": "ask", "externalBackend": { "kind": "codex" } }))
        .await
        .expect("sessions.create");
    let session_id = created["id"].as_str().unwrap().to_owned();
    // No team before the agent starts one, and no /swarm in Codex (Rainy's own does not apply to it).
    assert_eq!(rpc.call("external.team", json!({ "sessionId": session_id })).await.expect("external.team"), Value::Null);
    assert!(rpc.call("chat.send", json!({ "sessionId": session_id, "text": "/swarm split it" })).await.is_err());

    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "team_turn" })).await.expect("chat.send");
    let mut approved = false;
    let mut team_changed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(10)).await;
        if event == "external.teamChanged" && data["sessionId"] == session_id {
            team_changed = true;
        }
        if event == "session.state" && data["sessionId"] == session_id {
            if !approved
                && let Some(first) = data["approvals"].as_array().and_then(|list| list.first())
            {
                // Only the sub-agent's request reaches the chat, named after the sub-agent.
                assert_eq!(data["approvals"].as_array().unwrap().len(), 1, "approvals={}", data["approvals"]);
                assert_eq!(first["agent"], "@tester", "approval={first}");
                assert_eq!(first["reason"], "command");
                let call_id = first["toolCallId"].as_str().unwrap().to_owned();
                approved = true;
                rpc.call("chat.approve", json!({ "sessionId": session_id, "toolCallId": call_id, "decision": "allow" })).await.expect("approve sub-agent");
            }
            if approved && data["status"] == "idle" {
                break;
            }
        }
    }
    assert!(approved, "the sub-agent's approval must reach the chat");
    assert!(team_changed, "the interface must hear that the team changed");

    // The chat shows the sub-agent as one card with its answer, and the wait as a step; nothing of the child's own
    // thread lands in the chat's text.
    let snap = rpc.call("sessions.get", json!({ "sessionId": session_id })).await.expect("sessions.get");
    let entries = snap["entries"].to_string();
    assert!(entries.contains("Team done (accept)."), "entries={entries}");
    assert!(entries.contains("@tester"), "sub-agent card missing: {entries}");
    assert!(entries.contains("All 12 tests pass."), "sub-agent answer missing: {entries}");
    assert!(entries.contains("agent_wait"), "wait step missing: {entries}");

    let team = rpc.call("external.team", json!({ "sessionId": session_id })).await.expect("external.team");
    assert_eq!(team["source"], "codex", "team={team}");
    assert_eq!(team["sessionId"], session_id);
    let members = team["members"].as_array().expect("members");
    assert_eq!(members.len(), 2, "team={team}");
    assert_eq!(members[0]["kind"], "lead");
    assert_eq!(members[0]["status"], "idle", "the lead is idle once the chat is: {team}");
    assert_eq!(members[1]["id"], "thread-child-7");
    assert_eq!(members[1]["name"], "tester");
    assert_eq!(members[1]["status"], "done");
    assert_eq!(members[1]["model"], "gpt-5.3-codex");
    assert_eq!(members[1]["depth"], 1);
    let posts = team["posts"].as_array().expect("posts");
    assert!(posts.iter().any(|post| post["text"] == "Run the test suite" && post["to"] == json!(["tester"])), "posts={team}");
    assert!(posts.iter().any(|post| post["from"] == "tester" && post["text"] == "All 12 tests pass."), "posts={team}");
    // Only newer posts when asked for them.
    let last = team["lastPost"].as_u64().unwrap();
    let newer = rpc.call("external.team", json!({ "sessionId": session_id, "after": last })).await.expect("external.team after");
    assert!(newer["posts"].as_array().unwrap().is_empty(), "newer={newer}");

    let steps = rpc.call("external.teamMember", json!({ "sessionId": session_id, "memberId": "thread-child-7" })).await.expect("external.teamMember");
    let steps = steps.to_string();
    assert!(steps.contains("pytest -q"), "steps={steps}");
    assert!(steps.contains("All 12 tests pass."), "steps={steps}");
    assert!(rpc.call("external.teamMember", json!({ "sessionId": session_id, "memberId": "nobody" })).await.is_err());

    let log = std::fs::read_to_string(work.path().join("codex_mock_log.jsonl")).expect("codex log");
    assert!(log.lines().any(|line| line.contains("child_decision") && line.contains("\"accept\"")), "log={log}");

    // Multi-agent v2 in the next turn: the same team grows, the card opens on the spawn and closes on the wait.
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "team_v2" })).await.expect("chat.send v2");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut ran = false;
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(10)).await;
        if event == "session.state" && data["sessionId"] == session_id {
            ran |= data["status"] == "running";
            if ran && data["status"] == "idle" {
                break;
            }
        }
    }
    let snap = rpc.call("sessions.get", json!({ "sessionId": session_id })).await.expect("sessions.get v2");
    let entries = snap["entries"].to_string();
    assert!(entries.contains("V2 done."), "entries={entries}");
    assert!(entries.contains("@abcdef"), "v2 card missing: {entries}");
    assert!(entries.contains("Logs look clean."), "v2 card answer missing: {entries}");
    let team = rpc.call("external.team", json!({ "sessionId": session_id })).await.expect("external.team v2");
    let members = team["members"].as_array().expect("members");
    assert_eq!(members.len(), 3, "team={team}");
    assert_eq!(members[2]["name"], "abcdef");
    assert_eq!(members[2]["status"], "done");
    let posts = team["posts"].as_array().expect("posts");
    assert!(posts.iter().any(|post| post["text"] == "Summarize the logs" && post["to"] == json!(["abcdef"])), "posts={team}");
    assert_eq!(posts.iter().filter(|post| post["text"] == "Summarize the logs").count(), 1, "a spawn is posted once: {team}");
}

fn write_file(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Antigravity's own `/swarm` goes to it as typed, its commands reach the interface, and the swarm it runs is read
/// from its folders (`~/.gemini/antigravity/brain/<conversation>/.system_generated`) and followed as it changes.
#[tokio::test]
async fn acp_antigravity_swarm_command_team_and_commands() {
    let user_home = tempfile::tempdir().expect("user home");
    // Staged where Antigravity's folders are not; the mock moves them there once the swarm starts.
    let staged = user_home.path().join("staged-brain");
    let brain = user_home.path().join(".gemini").join("antigravity").join("brain");
    let generated = |id: &str| staged.join(id).join(".system_generated");
    // The mock's ACP session id is the conversation id.
    let lead = "acp-sess-1";
    write_file(&generated(lead).join("subagents/w1.json"), r#"{"conversationId":"w1","subagentDescriptor":{"typeName":"worker","role":"Swarm Worker (parser)"},"state":"SUBAGENT_STATE_ALIVE","spawnStepIndex":10}"#);
    write_file(&generated(lead).join("subagents/w2.json"), r#"{"conversationId":"w2","subagentDescriptor":{"typeName":"worker","role":"Swarm Worker (verifier)"},"state":"SUBAGENT_STATE_KILLED","spawnStepIndex":11}"#);
    write_file(
        &generated(lead).join("swarm/members.json"),
        r#"{"title":"Port the parser","members":{"coordinator":{"conversation_id":"acp-sess-1","role":"coordinator"},"parser":{"conversation_id":"w1","role":"worker","phase":"RUNNING","applied_model":"gemini-x"},"verifier":{"conversation_id":"w2","role":"worker","phase":"KILLED","killed":true}}}"#,
    );
    write_file(&generated(lead).join("swarm/plan.json"), r#"{"goal":{"title":"Parser","line":"Port it."},"tasks":{"parser":"Write the parser","verifier":"Check it"},"threads":[{"id":"t-a","title":"Core","goal":"Parse","tasks":["parser","verifier"]}]}"#);
    write_file(&generated(lead).join("swarm/board.jsonl"), "{\"seq\":1,\"agent\":\"coordinator\",\"text\":\"@parser start\",\"time\":\"2026-11-23 10:00:00\"}\n");
    let step = r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-23T01:00:05Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo test\""}}]}"#;
    write_file(&generated("w1").join("logs/transcript.jsonl"), &format!("{step}\n"));
    let generated = |id: &str| brain.join(id).join(".system_generated");

    let host = HostProcess::spawn_with_user_home(Some(user_home.path()));
    let cookie = host.auth_cookie().await;
    let ws = WsClient::connect(host.port, &cookie).await;
    let mut rpc = RpcSession::new(ws);
    let work = tempfile::tempdir().expect("workdir");
    let mock_bin = write_mock_cli(work.path(), "mock-agy", MOCK_ACP_PY);
    rpc.call("external.configure", json!({ "config": { "kind": "antigravity", "enabled": true, "authorized": true, "binary": mock_bin.to_string_lossy(), "args": ["acp"] } }))
        .await
        .expect("configure antigravity");
    let created = rpc
        .call("sessions.create", json!({ "cwd": work.path().to_string_lossy(), "permission": "ask", "externalBackend": { "kind": "antigravity" } }))
        .await
        .expect("sessions.create agy");
    let session_id = created["id"].as_str().unwrap().to_owned();

    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "/swarm Port the parser" })).await.expect("/swarm goes to Antigravity");
    let mut commands: Option<Value> = None;
    let mut ran = false;
    let mut found_live = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(10)).await;
        if event == "external.commands" && data["kind"] == "antigravity" {
            commands = Some(data["commands"].clone());
        }
        if event == "external.teamChanged" && data["sessionId"] == session_id {
            found_live = true;
        }
        if event == "session.state" && data["sessionId"] == session_id {
            ran |= data["status"] == "running";
            if ran && data["status"] == "idle" {
                break;
            }
        }
    }
    assert!(found_live, "the folder that appears while the chat runs is found then, not on the next message");
    // The commands listed right after `session/new`, the malformed one left out.
    let commands = commands.expect("the commands Antigravity listed reach the interface");
    assert_eq!(
        commands,
        json!([
            { "name": "swarm", "description": "Start a swarm", "hint": "task" },
            { "name": "teamwork", "description": "Start a team", "hint": "goal" },
            { "name": "plan", "description": "Plan first" }
        ])
    );
    let status = rpc.call("external.status", json!({})).await.expect("external.status");
    let agy = status["agents"].as_array().unwrap().iter().find(|agent| agent["kind"] == "antigravity").expect("agy row");
    assert_eq!(agy["commands"], commands, "a new chat with it knows them too");
    let log = std::fs::read_to_string(work.path().join("acp_mock_log.jsonl")).expect("acp log");
    assert!(log.contains("\"text\": \"/swarm Port the parser\""), "the command goes as typed: {log}");
    let snap = rpc.call("sessions.get", json!({ "sessionId": session_id })).await.expect("sessions.get");
    assert!(snap["entries"].to_string().contains("Swarm started."));

    let team = rpc.call("external.team", json!({ "sessionId": session_id })).await.expect("external.team");
    assert_eq!(team["source"], "antigravity", "team={team}");
    assert_eq!(team["sessionId"], session_id);
    assert_eq!(team["title"], "Parser");
    let members: Vec<(String, String, String)> = team["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| (member["name"].as_str().unwrap().to_owned(), member["kind"].as_str().unwrap().to_owned(), member["status"].as_str().unwrap().to_owned()))
        .collect();
    assert_eq!(
        members,
        vec![
            ("lead".to_owned(), "lead".to_owned(), "idle".to_owned()),
            ("parser".to_owned(), "worker".to_owned(), "idle".to_owned()),
            ("verifier".to_owned(), "verifier".to_owned(), "killed".to_owned()),
        ]
    );
    assert_eq!(team["threads"][0]["members"], json!(["parser", "verifier"]));
    assert_eq!(team["posts"].as_array().unwrap().len(), 1);
    let steps = rpc.call("external.teamMember", json!({ "sessionId": session_id, "memberId": "w1" })).await.expect("external.teamMember");
    assert!(steps.to_string().contains("cargo test"), "steps={steps}");
    assert!(rpc.call("external.teamMember", json!({ "sessionId": session_id, "memberId": "../w1" })).await.is_err());

    // A new post on the board is noticed while nobody asks.
    let mut board = std::fs::OpenOptions::new().append(true).open(generated(lead).join("swarm/board.jsonl")).unwrap();
    board.write_all(b"{\"seq\":2,\"agent\":\"parser\",\"text\":\"lexer done @coordinator\"}\n").unwrap();
    drop(board);
    let mut noticed = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while noticed.is_none() && tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(15)).await;
        if event == "external.teamChanged" && data["sessionId"] == session_id {
            noticed = Some(data);
        }
    }
    let noticed = noticed.expect("the board's new post is noticed");
    assert_eq!(noticed["lastPost"], 2);
    let newer = rpc.call("external.team", json!({ "sessionId": session_id, "after": 1 })).await.expect("external.team after");
    let posts = newer["posts"].as_array().unwrap();
    assert_eq!(posts.len(), 1, "newer={newer}");
    assert_eq!((posts[0]["from"].as_str(), posts[0]["to"].clone()), (Some("parser"), json!(["lead"])));
}

#[tokio::test]
async fn acp_antigravity_probe_stream_permission_resume_and_abort() {
    let host = HostProcess::spawn();
    let cookie = host.auth_cookie().await;
    let ws = WsClient::connect(host.port, &cookie).await;
    let mut rpc = RpcSession::new(ws);

    let work = tempfile::tempdir().expect("workdir");
    let mock_bin = write_mock_cli(work.path(), "mock-agy", MOCK_ACP_PY);

    // 1. Configure & explicitly authorize mock Antigravity ACP binary.
    rpc.call(
        "external.configure",
        json!({
            "config": {
                "kind": "antigravity",
                "enabled": true,
                "binary": mock_bin.to_string_lossy(),
                "args": ["acp"],
                "defaultModel": "gemini-3-pro",
                "defaultThinking": "high"
            }
        }),
    )
    .await
    .expect("configure antigravity");

    let auth_res = rpc
        .call("external.authorize", json!({ "kind": "antigravity", "cwd": work.path().to_string_lossy() }))
        .await
        .expect("authorize antigravity");
    let agy_auth = auth_res["agents"].as_array().unwrap().iter().find(|a| a["kind"] == "antigravity").expect("agy row");
    assert_eq!(agy_auth["authorized"], true);

    let probe_res = rpc
        .call("external.probe", json!({ "kind": "antigravity", "cwd": work.path().to_string_lossy() }))
        .await
        .expect("probe antigravity");
    let agy_status = probe_res["agents"].as_array().unwrap().iter().find(|a| a["kind"] == "antigravity").expect("agy row");
    assert_eq!(agy_status["installed"], true);
    assert_eq!(agy_status["version"], "agy 1.6.0-mock");
    assert_eq!(agy_status["models"][0]["id"], "gemini-3-pro");
    assert_eq!(agy_status["models"][0]["reasoningEfforts"], json!(["low", "high"]));

    // 2. Create Antigravity session & verify /swarm is rejected (compliance).
    let created = rpc
        .call(
            "sessions.create",
            json!({
                "cwd": work.path().to_string_lossy(),
                "permission": "ask",
                "externalBackend": { "kind": "antigravity" }
            }),
        )
        .await
        .expect("sessions.create agy");
    let session_id = created["id"].as_str().unwrap().to_owned();

    // 3. Turn 1: thought + message chunks + permission request answered with `always` (allow_always).
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "Refactor app.py" })).await.expect("send agy 1");
    let mut answered_perm = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(10)).await;
        if event == "session.state" && data["sessionId"] == session_id {
            if !answered_perm
                && let Some(arr) = data["approvals"].as_array()
                && let Some(first) = arr.first()
            {
                assert_eq!(first["reason"], "file-change");
                let call_id = first["toolCallId"].as_str().unwrap().to_owned();
                answered_perm = true;
                rpc.call("chat.approve", json!({ "sessionId": session_id, "toolCallId": call_id, "decision": "always" }))
                    .await
                    .expect("approve always");
            }
            if answered_perm && data["status"] == "idle" {
                break;
            }
        }
    }
    assert!(answered_perm, "must have answered ACP permission request");
    let snap = rpc.call("sessions.get", json!({ "sessionId": session_id })).await.expect("sessions.get agy");
    assert_eq!(snap["summary"]["externalThreadId"], "acp-sess-1");
    let entries_str = snap["entries"].to_string();
    assert!(entries_str.contains("Analyzing with Antigravity..."), "missing thought: {entries_str}");
    assert!(entries_str.contains("Hello Antigravity!"), "missing message: {entries_str}");
    assert!(entries_str.contains("(opt-always)"), "missing always optionId: {entries_str}");

    // 4. Turn 2: model switch + permission denied (`reject_once`).
    rpc.call(
        "chat.setModel",
        json!({ "sessionId": session_id, "provider": "external:antigravity", "model": "gemini-3-flash", "thinking": "low" }),
    )
    .await
    .expect("chat.setModel");
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "reject_perm" })).await.expect("send agy 2");
    let mut rejected_perm = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(10)).await;
        if event == "session.state" && data["sessionId"] == session_id {
            if !rejected_perm
                && let Some(arr) = data["approvals"].as_array()
                && let Some(first) = arr.first()
            {
                let call_id = first["toolCallId"].as_str().unwrap().to_owned();
                rejected_perm = true;
                rpc.call("chat.approve", json!({ "sessionId": session_id, "toolCallId": call_id, "decision": "deny" }))
                    .await
                    .expect("deny perm");
            }
            if rejected_perm && data["status"] == "idle" {
                break;
            }
        }
    }
    assert!(rejected_perm);
    let snap2 = rpc.call("sessions.get", json!({ "sessionId": session_id })).await.expect("sessions.get agy 2");
    assert!(snap2["entries"].to_string().contains("Outcome=opt-reject"));

    // 5. Turn 3: abort triggers `session/cancel`.
    rpc.call("chat.setModel", json!({
        "sessionId": session_id, "provider": "external:antigravity", "model": "gemini-3-flash", "thinking": "off"
    })).await.expect("disable reasoning using the selected model's ACP option");
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "slow_turn" })).await.expect("send agy slow");
    let mut aborted = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(10)).await;
        if !aborted && event == "session.stream" && data["sessionId"] == session_id {
            aborted = true;
            rpc.call("chat.abort", json!({ "sessionId": session_id })).await.expect("abort agy");
        }
        if aborted && event == "session.state" && data["sessionId"] == session_id && data["status"] == "idle" {
            break;
        }
    }
    assert!(aborted);

    let log = std::fs::read_to_string(work.path().join("acp_mock_log.jsonl")).expect("acp log");
    assert!(log.contains("\"session/set_model\""), "log={log}");
    assert!(log.contains("\"gemini-3-flash\""), "log={log}");
    assert!(log.contains("\"session/cancel\""), "log={log}");
    let options: Vec<_> = log.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["method"] == "session/set_config_option")
        .map(|event| (event["params"]["configId"].clone(), event["params"]["value"].clone())).collect();
    assert_eq!(options, [
        (json!("reasoning_effort"), json!("high")),
        (json!("flash_level"), json!("low")),
        (json!("flash_level"), json!("none")),
    ]);
}

#[tokio::test]
async fn antigravity_requires_explicit_authorize_before_running_cli() {
    let host = HostProcess::spawn();
    let cookie = host.auth_cookie().await;
    let ws = WsClient::connect(host.port, &cookie).await;
    let mut rpc = RpcSession::new(ws);

    let work = tempfile::tempdir().expect("workdir");
    let mock_bin = write_mock_cli(work.path(), "mock-agy", MOCK_ACP_PY);
    let log_path = work.path().join("acp_mock_log.jsonl");

    // Configure Antigravity WITHOUT `authorized: true` (matches fresh installs and legacy settings.json).
    rpc.call(
        "external.configure",
        json!({
            "config": {
                "kind": "antigravity",
                "enabled": true,
                "binary": mock_bin.to_string_lossy(),
                "args": ["acp"]
            }
        }),
    )
    .await
    .expect("configure antigravity");

    // Startup discovery (`external.status`), `external.quota`, and `external.probe` must NEVER launch ACP or login.
    let status = rpc.call("external.status", json!({})).await.expect("external.status");
    let agy = status["agents"].as_array().unwrap().iter().find(|a| a["kind"] == "antigravity").expect("agy row");
    assert_eq!(agy["installed"], true);
    assert_eq!(agy["authRequired"], true);
    assert_eq!(agy["authorized"], false);

    let _ = rpc
        .call("external.quota", json!({ "kind": "antigravity", "force": true, "cwd": work.path().to_string_lossy() }))
        .await
        .expect("external.quota");

    let probed = rpc
        .call("external.probe", json!({ "kind": "antigravity", "cwd": work.path().to_string_lossy() }))
        .await
        .expect("external.probe");
    let agy_probed = probed["agents"].as_array().unwrap().iter().find(|a| a["kind"] == "antigravity").expect("agy row");
    assert_eq!(agy_probed["version"], "agy 1.6.0-mock");
    assert_eq!(agy_probed["authorized"], false);
    assert!(agy_probed["models"].as_array().is_none_or(Vec::is_empty));
    assert!(!log_path.exists(), "must not invoke agy acp or --login before explicit authorize");

    // Sending a chat message while unauthorized fails cleanly without spawning `agy acp`.
    let created = rpc
        .call("sessions.create", json!({ "cwd": work.path().to_string_lossy(), "permission": "ask", "externalBackend": { "kind": "antigravity" } }))
        .await
        .expect("sessions.create");
    let session_id = created["id"].as_str().unwrap().to_owned();
    rpc.call("chat.send", json!({ "sessionId": session_id, "text": "hello" })).await.expect("chat.send");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let (event, data) = rpc.next_event(Duration::from_secs(5)).await;
        if event == "session.state" && data["sessionId"] == session_id && data["status"] == "error" {
            break;
        }
    }
    assert!(!log_path.exists(), "unauthorized chat turn must not spawn agy acp");

    // Explicit `external.authorize` runs `--login` once and unlocks model discovery.
    let auth = rpc
        .call("external.authorize", json!({ "kind": "antigravity", "cwd": work.path().to_string_lossy() }))
        .await
        .expect("external.authorize");
    let agy_auth = auth["agents"].as_array().unwrap().iter().find(|a| a["kind"] == "antigravity").expect("agy row");
    assert_eq!(agy_auth["authorized"], true);
    assert_eq!(agy_auth["models"][0]["id"], "gemini-3-pro");
    let log = std::fs::read_to_string(&log_path).expect("acp log after authorize");
    assert!(log.contains("\"login\": true"), "log={log}");

    // Revoking authorization clears `authorized` cleanly.
    let revoked = rpc
        .call("external.authorize", json!({ "kind": "antigravity", "revoke": true }))
        .await
        .expect("revoke");
    let agy_rev = revoked["agents"].as_array().unwrap().iter().find(|a| a["kind"] == "antigravity").expect("agy row");
    assert_eq!(agy_rev["authorized"], false);
}
