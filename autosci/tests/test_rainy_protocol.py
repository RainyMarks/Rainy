"""Rainy 后端（--rainy-run）的请求字段和响应判定。不启动真的 Rainy：替换掉进程调用，喂假的 stdout。"""
import argparse
import json
import os
import subprocess
import sys
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from autosci.agents import AGENTS  # noqa: E402
from autosci.config import DEFAULTS, deep_merge, model_for, model_overrides, use_rainy_default  # noqa: E402
from autosci.__main__ import _overrides, rainy_model_report  # noqa: E402
from autosci.llm import AgentCall, RainyRun, resolve_rainy  # noqa: E402

SCHEMA = {"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}
ALLOWED_KEYS = {"type", "properties", "required", "items", "enum", "minimum", "maximum", "additionalProperties",
                "description", "title", "default"}


def cfg(**backend):
    return deep_merge(DEFAULTS, {"backend": {"kind": "rainy", "rainy_cmd": "fake-rainy.exe", **backend}})


def call(**kw):
    base = dict(name="t", prompt="p", mode="text", role="text", model="anthropic/claude-sonnet-5-5",
                cwd=Path("C:/w"), schema=SCHEMA, timeout=600)
    base.update(kw)
    return AgentCall(**base)


def proc(stdout_obj, code=0, stderr=""):
    out = "" if stdout_obj is None else '{"kind":"progress"}\n' + json.dumps(stdout_obj)
    return subprocess.CompletedProcess(["x"], code, out, stderr)


def schema_keys(s, acc):
    if isinstance(s, dict):
        for k, v in s.items():
            if k == "properties":
                for sub in v.values():
                    schema_keys(sub, acc)
            else:
                acc.add(k)
                schema_keys(v, acc)
    elif isinstance(s, list):
        for x in s:
            schema_keys(x, acc)
    return acc


class RainyProtocolTest(unittest.TestCase):
    def test_request_fields(self):
        r = RainyRun(cfg())
        q = r.request(call(mode="code", max_tokens=5000, max_steps=0, web=True, effort="high", add_dirs=["C:/a"]))
        self.assertEqual(q["op"], "run")
        self.assertEqual(q["mode"], "auto")
        self.assertIsNone(q["maxSteps"])          # 0 → 用 Rainy 默认
        self.assertIsNone(q["resume"])            # v1 必须为 null
        self.assertTrue(q["web"])
        self.assertEqual(q["maxTokens"], 5000)
        self.assertEqual(q["maxMinutes"], 10)
        self.assertEqual(r.request(call(timeout=90))["maxMinutes"], 1.5)   # Rainy 接受小数
        self.assertEqual(q["addDirs"], ["C:/a"])
        self.assertEqual(r.request(call(max_steps=30))["mode"], "read")
        self.assertEqual(r.request(call(max_steps=30))["maxSteps"], 30)

    def test_success(self):
        r = RainyRun(cfg())
        resp = {"version": 1, "result": {"ok": True}, "text": "done", "usage": {"input": 10, "output": 5,
                "cacheRead": 100, "cacheWrite": 3}, "costUsd": 0.01, "sessionId": "s1",
                "transcriptPath": "C:/t/s1.jsonl", "stopReason": "submitted", "error": None,
                "warnings": ["effort: a/b has no `max`; the nearest level `high` is used"], "model": "a/b",
                "effort": "high", "steps": 3, "toolCalls": 2}
        with mock.patch.object(RainyRun, "_invoke", return_value=proc(resp)) as inv:
            res = r.run(call())
        self.assertFalse(res.is_error)
        self.assertEqual(res.output, {"ok": True})
        self.assertEqual(res.usage, {"input": 10, "output": 5, "cache_read": 100, "cache_write": 3})
        self.assertEqual(res.transcript, "C:/t/s1.jsonl")
        self.assertEqual(res.steps, 3)
        self.assertEqual(len(res.warnings), 1)
        self.assertEqual(inv.call_args.args[1], 600 + 120)   # 硬超时 = maxMinutes 加余量

    def test_failures(self):
        r = RainyRun(cfg())
        ok = {"result": {"ok": True}, "usage": {}, "stopReason": "submitted"}
        cases = {
            "steps": {**ok, "stopReason": "steps"},
            "cancelled": {**ok, "stopReason": "cancelled"},
            "budget": {**ok, "stopReason": "budget"},
            "error 字段": {**ok, "error": "boom"},
            "schema 但无结果": {**ok, "result": None},
        }
        for name, resp in cases.items():
            with self.subTest(name), mock.patch.object(RainyRun, "_invoke", return_value=proc(resp)):
                self.assertTrue(r.run(call()).is_error)
        start = json.dumps({"t": 1.0, "kind": "start", "sessionId": "s9", "transcriptPath": "C:/t/s9.jsonl"})
        with mock.patch.object(RainyRun, "_invoke", return_value=proc(None, code=1, stderr=start + "\ncrash")):
            res = r.run(call())
        self.assertTrue(res.is_error)
        self.assertIn("crash", res.text)
        self.assertEqual((res.session_id, res.transcript), ("s9", "C:/t/s9.jsonl"))   # 没有响应时从进度行找
        with mock.patch.object(RainyRun, "_invoke", return_value=proc(None, code=0)):   # 被安装程序结束：退出码 0、没有结果行
            res = r.run(call())
        self.assertTrue(res.is_error)
        self.assertEqual(res.text, "Rainy 退出却没有写出结果（退出码 0）")
        refused = {"version": 1, "result": None, "text": "", "usage": {}, "costUsd": None, "sessionId": "",
                   "transcriptPath": None, "stopReason": "error", "error": "schema: /x: `anyOf` is not supported",
                   "warnings": []}
        with mock.patch.object(RainyRun, "_invoke", return_value=proc(refused)):
            res = r.run(call())
        self.assertTrue(res.is_error)
        self.assertIn("anyOf", res.text)
        self.assertEqual(res.transcript, "")
        with mock.patch.object(RainyRun, "_invoke", side_effect=subprocess.TimeoutExpired("x", 1)):
            self.assertEqual(r.run(call()).stop_reason, "timeout")

    def test_models_and_exe(self):
        r = RainyRun(cfg())
        resp = {"version": 1, "models": [{"model": "a/b", "default": True, "local": False, "hasKey": True,
                "priceKnown": False, "reasoning": ["low", "high"]}], "webSearch": False, "error": None}
        with mock.patch.object(RainyRun, "_invoke", return_value=proc(resp)) as inv:
            info = r.models()
        self.assertEqual(info["models"][0]["model"], "a/b")
        self.assertFalse(info["webSearch"])
        self.assertEqual(inv.call_args.args[0], {"version": 1, "op": "models"})
        with mock.patch.dict(os.environ, {"RAINY_AGENT_EXE": "C:/R/RainyAgent.exe"}):
            self.assertEqual(resolve_rainy(cfg(rainy_cmd="")), "C:/R/RainyAgent.exe")
            self.assertEqual(resolve_rainy(cfg()), "fake-rainy.exe")   # 配置优先

    def test_agent_schemas_within_rainy_subset(self):
        for name, spec in AGENTS.items():
            with self.subTest(name):
                self.assertEqual(spec["schema"].get("type"), "object")   # Rainy 要求顶层是对象
                self.assertLessEqual(schema_keys(spec["schema"], set()), ALLOWED_KEYS)
        self.assertTrue(AGENTS["novelty_checker"].get("web"))

    def test_doctor_model_report(self):
        info = {"models": [
            {"model": "p/text", "hasKey": True, "priceKnown": True, "reasoning": ["low", "medium", "high"]},
            {"model": "p/code", "hasKey": True, "priceKnown": False, "reasoning": []},
            {"model": "p/nokey", "hasKey": False, "priceKnown": True, "reasoning": []}], "webSearch": False}
        c = deep_merge(cfg(), {"models": {"text": "p/text", "review": "p/text", "code": "p/code"},
                               "effort": {"text": "max", "review": "", "code": "high"}})
        ok, lines = rainy_model_report(info, c, task=True)
        text = "\n".join(lines)
        self.assertTrue(ok, text)
        self.assertIn("没有 max 档", text)
        self.assertIn("p/code：价格未知", text)
        self.assertIn("effort = high 不起作用", text)
        self.assertIn("查新智能体拿不到联网工具", text)
        self.assertNotIn("p/nokey", text)          # 任务没用到的模型不列
        ok, lines = rainy_model_report(info, deep_merge(c, {"models": {"review": "p/nokey"}}), task=True)
        self.assertFalse(ok)
        ok, lines = rainy_model_report(info, deep_merge(c, {"models": {"review": "x/missing"}}), task=True)
        self.assertFalse(ok)
        self.assertIn("x/missing：Rainy 里没有这个模型", "\n".join(lines))
        ok, lines = rainy_model_report(info, c, task=False)   # 没给任务：只列出模型
        self.assertTrue(ok)
        self.assertEqual(len(lines), 4)

    def test_rainy_default_model(self):
        info = {"models": [{"model": "p/a"}, {"model": "p/def", "default": True}, {"model": "local-x"}]}
        # 默认配置的 sonnet / opus 换成 Rainy 的默认模型；provider/model 写法和 Rainy 里有的名字不动
        c = deep_merge(cfg(), {"models": {"code": "local-x"},
                               "agent_models": {"reviewer": "opus", "selector": "p/a"}})
        lines = use_rainy_default(c, info)
        self.assertEqual(c["models"], {"text": "p/def", "review": "p/def", "code": "local-x"})
        self.assertEqual(c["agent_models"], {"reviewer": "p/def", "selector": "p/a"})
        self.assertEqual(len(lines), 1)
        self.assertIn("models.text = 'sonnet'", lines[0])
        self.assertIn("agent_models.reviewer = 'opus'", lines[0])
        self.assertIn("p/def", lines[0])
        self.assertEqual(use_rainy_default(c, info), [])       # 都已是可用写法：不改、不说明
        with self.assertRaises(ValueError):                     # 要换却没有默认模型
            use_rainy_default(cfg(), {"models": [{"model": "p/a"}]})
        # --model：三个角色都用它，agent_models 的单独指定仍然生效
        args = argparse.Namespace(model="p/x", backend="rainy", budget_usd=None, budget_tokens=None,
                                  runner=None, server=None)
        c = deep_merge(deep_merge(cfg(), {"agent_models": {"reviewer": "p/r"}}), _overrides(args))
        self.assertEqual({model_for(c, a, s["role"]) for a, s in AGENTS.items()}, {"p/x", "p/r"})
        self.assertEqual(model_for(c, "reviewer", "review"), "p/r")
        self.assertEqual(use_rainy_default(c, info), [])
        self.assertEqual(model_overrides(None), {})


if __name__ == "__main__":
    unittest.main()
