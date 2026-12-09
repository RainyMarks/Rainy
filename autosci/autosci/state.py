"""运行状态：每一步的结果存进 state.json，中断后重跑同一命令即从断点继续。

给界面（例如 Rainy 的“科研流水线”面板）读的文件，格式见 docs/rainy-integration.md：
- state.json    整体状态（阶段、想法表、评测约定、最佳想法、结果）
- run.log       人读的进度日志
- events.jsonl  结构化事件流（阶段切换、智能体调用、评测、想法状态变化）
- ledger.jsonl  每次智能体调用的花费和 token
- control.json  界面写入 {"pause": true} 请求暂停；编排程序在每次智能体调用（含重试）和评测之前检查
"""
from __future__ import annotations

import json
import os
import time
from pathlib import Path
from typing import Any, Callable

SCHEMA_VERSION = 1


class Paused(RuntimeError):
    pass


def weighted_tokens(usage: dict | None) -> float:
    """等效 token：输入 + 缓存写入 + 输出 + 0.1 × 缓存读取（缓存读取约为正常输入价格的十分之一）。"""
    u = usage or {}
    return (float(u.get("input") or 0) + float(u.get("cache_write") or 0) + float(u.get("output") or 0)
            + 0.1 * float(u.get("cache_read") or 0))


class RunState:
    def __init__(self, run_dir: Path):
        self.dir = Path(run_dir)
        self.dir.mkdir(parents=True, exist_ok=True)
        self.path = self.dir / "state.json"
        self.ledger_path = self.dir / "ledger.jsonl"
        self.log_path = self.dir / "run.log"
        self.events_path = self.dir / "events.jsonl"
        self.control_path = self.dir / "control.json"
        if self.path.exists():
            self.data = json.loads(self.path.read_text(encoding="utf-8"))
        else:
            self.data = {"schema": SCHEMA_VERSION, "steps": {}, "ideas": {}, "info": {}, "stage": "start",
                         "created": time.time(), "pid": os.getpid()}
            self.save()
        self.data["pid"] = os.getpid()

    # ---------- 持久化 ----------
    def save(self) -> None:
        self.data["updated"] = time.time()
        tmp = self.path.with_suffix(".tmp")
        tmp.write_text(json.dumps(self.data, ensure_ascii=False, indent=2), encoding="utf-8")
        os.replace(tmp, self.path)

    def step(self, key: str, fn: Callable[[], Any]) -> Any:
        """做过的步骤直接返回存下的结果；没做过的执行并存盘。"""
        steps = self.data["steps"]
        if key in steps:
            return steps[key]
        result = fn()
        steps[key] = result
        self.save()
        return result

    def done(self, key: str) -> bool:
        return key in self.data["steps"]

    @property
    def info(self) -> dict:
        return self.data["info"]

    @property
    def ideas(self) -> dict:
        return self.data["ideas"]

    def set_stage(self, stage: str) -> None:
        self.data["stage"] = stage
        self.save()
        self.log(f"===== 阶段：{stage} =====")
        self.event("stage", stage=stage)

    # ---------- 控制 ----------
    def check_control(self) -> None:
        if not self.control_path.exists():
            return
        try:
            ctl = json.loads(self.control_path.read_text(encoding="utf-8") or "{}")
        except json.JSONDecodeError:
            return
        if ctl.get("pause"):
            raise Paused("界面请求暂停（control.json 里 pause=true）")

    # ---------- 日志、事件与账本 ----------
    def log(self, msg: str) -> None:
        line = f"[{time.strftime('%m-%d %H:%M:%S')}] {msg}"
        print(line, flush=True)
        with open(self.log_path, "a", encoding="utf-8") as f:
            f.write(line + "\n")

    def event(self, kind: str, **data) -> None:
        with open(self.events_path, "a", encoding="utf-8") as f:
            f.write(json.dumps({"t": round(time.time(), 3), "kind": kind, **data}, ensure_ascii=False) + "\n")

    def record_call(self, entry: dict) -> None:
        with open(self.ledger_path, "a", encoding="utf-8") as f:
            f.write(json.dumps({"t": round(time.time(), 3), **entry}, ensure_ascii=False) + "\n")

    def _ledger(self):
        if not self.ledger_path.exists():
            return []
        out = []
        for line in self.ledger_path.read_text(encoding="utf-8").splitlines():
            try:
                out.append(json.loads(line))
            except json.JSONDecodeError:
                pass
        return out

    def spent_usd(self) -> float:
        return sum(float(e.get("cost_usd") or 0) for e in self._ledger())

    def spent_tokens(self) -> float:
        return sum(weighted_tokens(e.get("usage")) for e in self._ledger())

    def cost_by_agent(self) -> dict:
        out: dict = {}
        for e in self._ledger():
            a = out.setdefault(e.get("agent", "?"), {"calls": 0, "cost_usd": 0.0, "tokens": 0.0, "seconds": 0.0})
            a["calls"] += 1
            a["cost_usd"] += float(e.get("cost_usd") or 0)
            a["tokens"] += weighted_tokens(e.get("usage"))
            a["seconds"] += float(e.get("seconds") or 0)
        return out
