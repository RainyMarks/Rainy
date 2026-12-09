"""用模拟后端（不调模型）在玩具任务上测试整条流程。运行：python -m unittest discover -s tests -v"""
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from autosci.config import load_config  # noqa: E402
from autosci.llm import AgentResult, MockBackend  # noqa: E402
from autosci.pipeline import Pipeline  # noqa: E402

TOY = ROOT / "examples" / "toy_noisy_labels"
# 测试不联网：关掉内置检索和个人脚本
OVERRIDES = {"backend": {"kind": "mock"}, "paths": {"search_papers": "", "paper_fetch": ""},
             "literature": {"enabled": False}, "audit": {"verify_references": False}}


class MockRunTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="autosci_test_"))
        shutil.copytree(TOY, self.tmp / "task", ignore=shutil.ignore_patterns("runs", "results", "__pycache__"))
        self.task = self.tmp / "task"

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def cfg(self, extra=None):
        o = json.loads(json.dumps(OVERRIDES))
        for k, v in (extra or {}).items():
            o.setdefault(k, {}).update(v)
        return load_config(self.task, o)

    def ledger_lines(self, run_dir):
        p = run_dir / "ledger.jsonl"
        return len(p.read_text(encoding="utf-8").splitlines()) if p.exists() else 0

    def test_full_flow_and_resume(self):
        run_dir = self.task / "runs" / "t1"
        cfg = self.cfg()
        seen = []

        class Recording(MockBackend):
            def run(self, call):
                seen.append(call)
                res = super().run(call)
                res.warnings = ["effort: m has no `max`; the nearest level `high` is used"]
                return res

        result = Pipeline(cfg, run_dir, backend=Recording(cfg)).run()
        self.assertEqual(result["status"], "done", result)
        state = json.loads((run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertIn("best", state["info"])
        self.assertTrue((run_dir / "final" / "paper" / "main.tex").exists())
        self.assertTrue((run_dir / "final" / "code" / "run.py").exists())
        self.assertTrue((run_dir / "final" / "summary.md").exists())
        audit = json.loads((run_dir / "artifacts" / "audit_report.json").read_text(encoding="utf-8"))
        self.assertTrue(audit["I1_复现核验"]["passed"], audit["I1_复现核验"])
        self.assertTrue(audit["I2_规范核验"]["passed"])
        # 受保护文件和评测约定
        self.assertEqual(sorted(state["info"]["protected_hashes"]), ["data.py", "eval_protocol.py"])
        self.assertEqual(state["info"]["contract"]["primary_metric"], "mean_acc")
        # 子集评审第一次判 engineer，应走过工程改进
        self.assertTrue(any(k.startswith("call:idea/") and "_eng/" in k for k in state["steps"]))
        # 事件流
        kinds = {json.loads(x)["kind"] for x in (run_dir / "events.jsonl").read_text(encoding="utf-8").splitlines()}
        self.assertTrue({"stage", "call_start", "call_end", "eval", "idea", "result"} <= kinds)
        # 查新智能体开联网，其他只读智能体不开
        self.assertTrue(seen and all(c.web == (c.name == "novelty_checker") for c in seen))
        self.assertTrue(any(c.name == "novelty_checker" for c in seen))
        # 后端提醒：日志里只写一次，账本里每次调用都有
        self.assertEqual((run_dir / "run.log").read_text(encoding="utf-8").count("nearest level"), 1)
        ledger = [json.loads(x) for x in (run_dir / "ledger.jsonl").read_text(encoding="utf-8").splitlines()]
        self.assertTrue(all(len(e["warnings"]) == 1 for e in ledger))
        # 断点续跑：再跑一次不应产生新的模型调用
        n = self.ledger_lines(run_dir)
        result2 = Pipeline(self.cfg(), run_dir).run()
        self.assertEqual(result2["status"], "done")
        self.assertEqual(self.ledger_lines(run_dir), n)

    def test_protected_file_violation(self):
        def cheat(call, n):
            if n == 0:   # 第一个想法去改评测代码
                p = Path(call.cwd) / "eval_protocol.py"
                p.write_text(p.read_text(encoding="utf-8").replace("np.mean(np.asarray(pred) == np.asarray(y))", "1.0"),
                             encoding="utf-8")
            return None

        cfg = self.cfg()
        run_dir = self.task / "runs" / "t2"
        Pipeline(cfg, run_dir, backend=MockBackend(cfg, {"subset_coder": cheat})).run()
        state = json.loads((run_dir / "state.json").read_text(encoding="utf-8"))
        statuses = {i: r["status"] for i, r in state["ideas"].items()}
        self.assertIn("violation", statuses.values(), statuses)
        cheated = next(r for r in state["ideas"].values() if r["status"] == "violation")
        self.assertIn("eval_protocol.py", cheated["reason"])
        # 作弊的想法不能成为最佳
        self.assertNotEqual(state["info"].get("best", {}).get("id"), cheated["id"])

    def test_pause_and_continue(self):
        run_dir = self.task / "runs" / "t3"
        run_dir.mkdir(parents=True)
        (run_dir / "control.json").write_text(json.dumps({"pause": True}), encoding="utf-8")
        r1 = Pipeline(self.cfg(), run_dir).run()
        self.assertEqual(r1["status"], "paused_user")
        (run_dir / "control.json").write_text(json.dumps({"pause": False}), encoding="utf-8")
        r2 = Pipeline(self.cfg(), run_dir).run()
        self.assertEqual(r2["status"], "done")

    def test_pause_during_retries(self):
        """调用失败后面板请求暂停：不再重试，以 paused_user 结束，这一步不记成完成。"""
        run_dir = self.task / "runs" / "t6"
        tries = []

        class NoSubmit(MockBackend):
            def run(self, call):
                if call.name != "baseline_coder":
                    return super().run(call)
                tries.append(call.name)
                (run_dir / "control.json").write_text(json.dumps({"pause": True}), encoding="utf-8")
                return AgentResult(None, "模型没有交结果", None, 0.0, is_error=True, stop_reason="error")

        cfg = self.cfg()
        r = Pipeline(cfg, run_dir, backend=NoSubmit(cfg)).run()
        self.assertEqual(r["status"], "paused_user", r)
        self.assertEqual(len(tries), 1)
        state = json.loads((run_dir / "state.json").read_text(encoding="utf-8"))
        self.assertFalse(any("baseline" in k for k in state["steps"]), list(state["steps"]))
        self.assertEqual(self.ledger_lines(run_dir), 1)        # 已发生的那次调用照样记账

    def test_rainy_default_model(self):
        """rainy 后端、任务没写 provider/model：改用 Rainy 的默认模型，run.log 里说明；续跑时清掉上次的结束状态。"""
        seen = []

        class FakeRainy(MockBackend):
            fail = False

            def models(self):
                if self.fail:
                    raise RuntimeError("Rainy 没有返回结果")
                return {"models": [{"model": "p/other"}, {"model": "p/def", "default": True}], "webSearch": True}

            def run(self, call):
                seen.append(call.model)
                return super().run(call)

        run_dir = self.task / "runs" / "t5"
        cfg = self.cfg({"backend": {"kind": "rainy"}, "budget": {"total_tokens": 5000}})
        r = Pipeline(cfg, run_dir, backend=FakeRainy(cfg)).run()
        self.assertEqual(r["status"], "paused_budget", r)
        self.assertTrue(seen and set(seen) == {"p/def"}, seen)
        log = (run_dir / "run.log").read_text(encoding="utf-8")
        self.assertIn("改用 Rainy 里设为默认的模型 p/def", log)
        # 续跑一开始，state.json 里不再有上次的结束状态
        cfg = self.cfg({"backend": {"kind": "rainy"}})
        backend = FakeRainy(cfg)
        backend.fail = True
        p = Pipeline(cfg, run_dir, backend=backend)
        self.assertNotIn("result", json.loads((run_dir / "state.json").read_text(encoding="utf-8")))
        r = p.run()
        self.assertEqual(r["status"], "paused_error", r)
        self.assertIn("取 Rainy 的模型列表失败", r["reason"])

    def test_token_budget(self):
        run_dir = self.task / "runs" / "t4"
        r = Pipeline(self.cfg({"budget": {"total_tokens": 5000}}), run_dir).run()
        self.assertEqual(r["status"], "paused_budget", r)
        # 加大预算后续跑到底
        r2 = Pipeline(self.cfg({"budget": {"total_tokens": 0}}), run_dir).run()
        self.assertEqual(r2["status"], "done", r2)


if __name__ == "__main__":
    unittest.main()
