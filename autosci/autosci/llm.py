"""模型后端。每个智能体是一次无界面调用，分两种模式：

- text：只读（读文件、搜索），返回符合 JSON Schema 的结构化结果；
- code：在工作目录里写代码、跑命令（完全自动），最后也返回结构化结果。

后端：
- claude：`claude -p`（Claude Code 无界面模式），用 --json-schema 拿结构化结果；
- rainy：`RainyAgent.exe --rainy-run`，请求/响应格式见 docs/rainy-integration.md 第 3 节；
- mock：不调模型，测试编排流程用。
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path

TEXT_TOOLS = "Read,Glob,Grep"

# 在 Claude 桌面应用的会话里启动本程序时，这些变量会让子进程进入精简/嵌套模式；在普通终端里不存在。
_HOST_SESSION_VARS = [
    "CLAUDECODE", "CLAUDE_CODE_SIMPLE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_HOST_SESSION_ID", "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN", "CLAUDE_CODE_SDK_HAS_HOST_AUTH_REFRESH",
]


class BudgetExceeded(RuntimeError):
    pass


class AgentFailed(RuntimeError):
    pass


@dataclass
class AgentCall:
    name: str
    prompt: str
    mode: str                 # text | code
    role: str                 # text | review | code
    model: str
    cwd: Path
    add_dirs: list = field(default_factory=list)   # 额外可读目录
    schema: dict | None = None
    max_usd: float = 0.0
    max_tokens: int = 0       # 等效 token：input + cache_write + output + 0.1 × cache_read
    max_steps: int = 0        # 0 = 后端默认
    web: bool = False         # 是否给联网搜索/读网页工具
    timeout: int = 1800
    effort: str = ""
    system: str = ""          # 追加的系统提示（公共规则）


@dataclass
class AgentResult:
    output: dict | None
    text: str
    cost_usd: float | None
    seconds: float
    usage: dict = field(default_factory=dict)      # input / output / cache_read / cache_write
    session_id: str = ""
    is_error: bool = False
    stop_reason: str = ""
    transcript: str = ""      # 完整会话记录文件（rainy 后端提供）
    warnings: list = field(default_factory=list)   # 后端对请求的提醒，例如推理档位被换成了最接近的
    steps: int = 0            # 模型轮数
    raw: dict | None = None


def resolve_exe(cmd: str) -> str:
    """Windows 上 `claude` 是 .cmd 包装，直接调用真正的 claude.exe，避免 cmd.exe 弄坏 JSON 参数。"""
    path = shutil.which(cmd) or cmd
    if path.lower().endswith((".cmd", ".bat", ".ps1")):
        exe = Path(path).parent / "node_modules" / "@anthropic-ai" / "claude-code" / "bin" / "claude.exe"
        if exe.exists():
            return str(exe)
    return path


def child_env() -> dict:
    env = dict(os.environ)
    for k in _HOST_SESSION_VARS:
        env.pop(k, None)
    env["PYTHONUTF8"] = "1"
    return env


def _last_json(text: str) -> dict | None:
    text = (text or "").strip()
    if not text:
        return None
    try:
        v = json.loads(text)
        return v if isinstance(v, dict) else None
    except json.JSONDecodeError:
        pass
    for line in reversed(text.splitlines()):
        line = line.strip()
        if line.startswith("{"):
            try:
                v = json.loads(line)
                if isinstance(v, dict):
                    return v
            except json.JSONDecodeError:
                continue
    i = text.find('{"')
    if i >= 0:
        try:
            v = json.loads(text[i:])
            return v if isinstance(v, dict) else None
        except json.JSONDecodeError:
            pass
    return None


class ClaudeCLI:
    def __init__(self, cfg: dict):
        b = cfg["backend"]
        self.exe = resolve_exe(b["claude_cmd"])
        self.setting_sources = b["setting_sources"]
        self.extra = list(b.get("extra_args") or [])

    def build_cmd(self, call: AgentCall) -> list:
        cmd = [self.exe, "-p", "--output-format", "json", "--model", call.model, "--strict-mcp-config"]
        if self.setting_sources:
            cmd += ["--setting-sources", self.setting_sources]
        if call.system:
            cmd += ["--append-system-prompt", call.system]
        if call.schema:
            cmd += ["--json-schema", json.dumps(call.schema, ensure_ascii=False)]
        if call.max_usd:
            cmd += ["--max-budget-usd", f"{call.max_usd:.2f}"]
        if call.effort:
            cmd += ["--effort", call.effort]
        for d in call.add_dirs:
            cmd += ["--add-dir", str(d)]
        if call.mode == "code":
            cmd += ["--permission-mode", "bypassPermissions"]
        else:
            tools = TEXT_TOOLS + (",WebSearch,WebFetch" if call.web else "")
            cmd += ["--tools", tools, "--permission-mode", "dontAsk", "--allowedTools", tools]
        return cmd + self.extra

    def run(self, call: AgentCall) -> AgentResult:
        t0 = time.time()
        try:
            proc = subprocess.run(self.build_cmd(call), input=call.prompt, capture_output=True, text=True,
                                  encoding="utf-8", errors="replace", cwd=str(call.cwd),
                                  timeout=call.timeout, env=child_env())
        except subprocess.TimeoutExpired:
            return AgentResult(None, f"超时（{call.timeout} 秒）", None, time.time() - t0, is_error=True,
                               stop_reason="timeout")
        data = _last_json(proc.stdout) or {}
        out = data.get("structured_output")
        if out is None and call.schema and data.get("result"):
            out = _last_json(str(data["result"]))
        u = data.get("usage") or {}
        usage = {"input": u.get("input_tokens", 0), "output": u.get("output_tokens", 0),
                 "cache_read": u.get("cache_read_input_tokens", 0),
                 "cache_write": u.get("cache_creation_input_tokens", 0)}
        is_err = bool(data.get("is_error")) or proc.returncode != 0 or (call.schema is not None and out is None)
        text = str(data.get("result") or proc.stderr[-2000:] or proc.stdout[-2000:])
        cost = data.get("total_cost_usd")
        return AgentResult(out, text, float(cost) if cost is not None else None, time.time() - t0, usage,
                           session_id=str(data.get("session_id") or ""), is_error=is_err,
                           stop_reason=str(data.get("terminal_reason") or data.get("stop_reason") or ""),
                           steps=int(data.get("num_turns") or 0), raw=data or None)


RAINY_FAIL_STOPS = ("error", "timeout", "budget", "steps", "cancelled")


def progress_lines(stderr: str) -> list:
    """Rainy 的进度：stderr 每行一个 JSON（kind 为 start / tool / toolError / usage / text）。其他行忽略。"""
    out = []
    for line in (stderr or "").splitlines():
        line = line.strip()
        if line.startswith("{"):
            try:
                v = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(v, dict):
                out.append(v)
    return out


def resolve_rainy(cfg: dict) -> str:
    """优先用配置；没填时用 Rainy 启动本程序时设的 RAINY_AGENT_EXE；再找 PATH。"""
    return (cfg["backend"].get("rainy_cmd") or os.environ.get("RAINY_AGENT_EXE")
            or shutil.which("RainyAgent") or "")


class RainyRun:
    """`RainyAgent.exe --rainy-run`：stdin 一个请求 JSON，stdout 最后一行是响应 JSON，stderr 每行一个进度事件。
    协议见 docs/rainy-integration.md 第 3 节。"""

    def __init__(self, cfg: dict):
        self.exe = resolve_rainy(cfg)

    def _invoke(self, req: dict, timeout: int):
        if not self.exe:
            raise FileNotFoundError("没有找到 Rainy：在 backend.rainy_cmd 里填 RainyAgent.exe 的路径，"
                                    "或由 Rainy 启动本程序（会设 RAINY_AGENT_EXE）")
        return subprocess.run([self.exe, "--rainy-run"], input=json.dumps(req, ensure_ascii=False),
                              capture_output=True, text=True, encoding="utf-8", errors="replace",
                              timeout=timeout, env=child_env())

    def models(self) -> dict:
        """op=models：用户在 Rainy 里配好的模型（每项有 model、default、local、hasKey、priceKnown、reasoning），
        以及 webSearch（有没有可用的联网工具）。"""
        proc = self._invoke({"version": 1, "op": "models"}, 120)
        data = _last_json(proc.stdout)
        if data is None:
            raise RuntimeError(f"Rainy 没有返回结果（退出码 {proc.returncode}）：{proc.stderr[-500:]}")
        if data.get("error"):
            raise RuntimeError(str(data["error"]))
        data["models"] = list(data.get("models") or [])
        return data

    def request(self, call: AgentCall) -> dict:
        return {
            "version": 1,
            "op": "run",
            "cwd": str(call.cwd),
            "addDirs": [str(d) for d in call.add_dirs],
            "prompt": call.prompt,
            "appendSystemPrompt": call.system or None,
            "model": call.model,
            "mode": "auto" if call.mode == "code" else "read",
            "schema": call.schema,
            "maxCostUsd": call.max_usd or None,
            "maxTokens": call.max_tokens or None,
            "maxSteps": call.max_steps or None,
            "maxMinutes": round(call.timeout / 60, 2),
            "web": bool(call.web),
            "effort": call.effort or None,
            "resume": None,
        }

    def run(self, call: AgentCall) -> AgentResult:
        t0 = time.time()
        try:
            proc = self._invoke(self.request(call), call.timeout + 120)   # Rainy 按 maxMinutes 自己超时，这里留余量
        except subprocess.TimeoutExpired:
            return AgentResult(None, "超时", None, time.time() - t0, is_error=True, stop_reason="timeout")
        except FileNotFoundError as e:
            return AgentResult(None, str(e), None, 0.0, is_error=True, stop_reason="error")
        data = _last_json(proc.stdout) or {}
        # 没写出响应时，会话 id 和记录路径只能从 stderr 的 start 进度行里找
        start = next((p for p in progress_lines(proc.stderr) if p.get("kind") == "start"), {})
        u = data.get("usage") or {}
        usage = {"input": u.get("input", 0), "output": u.get("output", 0),
                 "cache_read": u.get("cacheRead", 0), "cache_write": u.get("cacheWrite", 0)}
        out = data.get("result")
        stop = str(data.get("stopReason") or "")
        # 写出了响应 JSON 时 Rainy 以 0 退出；非 0 表示连响应都没写出来
        is_err = (proc.returncode != 0 or not data or bool(data.get("error")) or stop in RAINY_FAIL_STOPS
                  or (call.schema is not None and not isinstance(out, dict)))
        if data.get("error"):
            text = str(data["error"])
        elif not data:
            # 例如 Rainy 安装更新时结束了正在跑的调用：没有响应，退出码可能是 0。按失败重试
            text = (f"Rainy 退出却没有写出结果（退出码 {proc.returncode}）"
                    + (f"：{proc.stderr[-2000:]}" if proc.stderr.strip() else ""))
        elif is_err and stop:
            text = f"stopReason={stop}" + (f"：{data['text']}" if data.get("text") else "")
        else:
            text = str(data.get("text") or proc.stderr[-2000:])
        cost = data.get("costUsd")
        return AgentResult(out if isinstance(out, dict) else None, text,
                           float(cost) if cost is not None else None, time.time() - t0, usage,
                           session_id=str(data.get("sessionId") or start.get("sessionId") or ""),
                           is_error=is_err, stop_reason=stop,
                           transcript=str(data.get("transcriptPath") or start.get("transcriptPath") or ""),
                           warnings=[str(w) for w in data.get("warnings") or []],
                           steps=int(data.get("steps") or 0),
                           raw={"response": data, "progress_tail": proc.stderr[-4000:]})


class MockBackend:
    """不调模型的假后端，用来测试编排流程。按智能体名返回固定结果，测试可用 script 覆盖。"""

    def __init__(self, cfg: dict, script: dict | None = None):
        self.cfg = cfg
        self.counts: dict = {}
        self.script = script or {}

    def run(self, call: AgentCall) -> AgentResult:
        from .mock_outputs import mock_output
        n = self.counts.get(call.name, 0)
        self.counts[call.name] = n + 1
        out = mock_output(call, n, self.script)
        return AgentResult(out, "mock", 0.0, 0.0, {"input": 1000, "output": 200}, session_id=f"mock-{call.name}-{n}")


def make_backend(cfg: dict):
    kind = cfg["backend"]["kind"]
    if kind == "claude":
        return ClaudeCLI(cfg)
    if kind == "rainy":
        return RainyRun(cfg)
    if kind == "mock":
        return MockBackend(cfg)
    raise ValueError(f"未知后端：{kind}")
