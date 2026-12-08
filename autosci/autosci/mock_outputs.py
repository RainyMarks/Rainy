"""模拟后端的固定输出：不调模型，只用来测试编排流程（循环、断点续跑、完整性检查）。

测试可以传 script={智能体名: dict | list | 函数(call, n)} 覆盖默认行为。
"""
from __future__ import annotations

import re
from pathlib import Path


def _idea(title: str, parents=None) -> dict:
    d = {"title": title, "claim": f"{title} 能提升主指标", "assumption_challenged": "（模拟）",
         "mechanism": "（模拟）", "method": "（模拟）", "addresses": ["L1"], "expected_effect": "（模拟）",
         "falsification": "（模拟）", "search_queries": ["mock query"]}
    if parents is not None:
        d["parent_ids"] = parents
    return d


def _touch_code(call, n: int) -> dict:
    target = Path(call.cwd) / "model.py"
    if target.exists():
        with open(target, "a", encoding="utf-8") as f:
            f.write(f"\n# mock change by {call.name} #{n}\n")
    return {"status": "ok", "summary": "模拟实现", "changes": ["model.py"], "notes_for_critic": "模拟"}


def _write_paper(call, n: int) -> dict:
    cwd = Path(call.cwd)
    (cwd / "main.tex").write_text("\\documentclass{article}\\begin{document}Mock paper.\\cite{vaswani2017}\\end{document}\n",
                                  encoding="utf-8")
    (cwd / "references.bib").write_text(
        "@inproceedings{vaswani2017,\n  title = {Attention Is All You Need},\n  year = {2017}\n}\n", encoding="utf-8")
    return {"status": "ok", "summary": "模拟论文", "main_file": str(cwd / "main.tex")}


def _enhance(call, n: int) -> dict:
    cwd = Path(call.cwd)
    with open(cwd / "main.tex", "a", encoding="utf-8") as f:
        f.write(f"% revised {n}\n")
    (cwd / "revision_notes.md").write_text(f"- 第 {n} 次修订（模拟）\n", encoding="utf-8")
    return {"status": "ok", "summary": "模拟修订", "main_file": str(cwd / "main.tex")}


def _diagnose(call, n: int) -> dict:
    p = Path(call.cwd) / "analysis" / "diagnosis.md"
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text("# 诊断（模拟）\n", encoding="utf-8")
    return {"summary": "模拟诊断", "report_file": str(p),
            "failure_conditions": [{"condition": "高噪声", "evidence": "模拟", "magnitude": "大"}]}


def _gen_ideas(call, n: int) -> dict:
    m = re.search(r"提出 (\d+) 个", call.prompt)
    k = int(m.group(1)) if m else 1
    return {"ideas": [_idea(f"模拟想法{n}-{j}") for j in range(k)]}


def _runs(prefix: str):
    def f(call, n):
        return {"runs": [{"id": f"{prefix}1", "cmd": f"python run.py --out results/x_{prefix}1_{n}.json",
                          "metrics_file": f"results/x_{prefix}1_{n}.json", "description": "模拟"}],
                "summary": "模拟"}
    return f


DEFAULTS = {
    "baseline_coder": lambda c, n: {"status": "ok", "subset_cmd": "", "full_cmd": "", "metrics_file": "",
                                    "primary_metric": "", "higher_is_better": True, "protected": [],
                                    "sota_reported": [], "subset_description": "模拟子集", "notes": "模拟"},
    "diagnostician": _diagnose,
    "limitation_extractor": lambda c, n: {"limitations": [{"id": f"L{n + 1}", "title": f"局限{n + 1}",
                                                           "description": "模拟", "evidence": "模拟",
                                                           "actionable": True}]},
    "limitation_verifier": lambda c, n: {"verdict": "refine" if n == 0 else "accept",
                                         "missing": ["再补一条"] if n == 0 else [], "feedback": "模拟"},
    "idea_generator": _gen_ideas,
    "novelty_checker": lambda c, n: {"novelty_score": 9 - (n % 4), "closest_work": "模拟", "overlap": "模拟",
                                     "verdict": "novel"},
    "subset_coder": _touch_code,
    "fullset_coder": _touch_code,
    "engineer": _touch_code,
    "subset_critic": lambda c, n: {"verdict": "engineer" if n == 0 else "good", "feedback": "模拟", "analysis": "模拟"},
    "fullset_critic": lambda c, n: {"verdict": "good", "feedback": "模拟", "analysis": "模拟"},
    "idea_evolver": lambda c, n: {"ideas": [_idea(f"进化想法{n}", parents=["S0_1"])]},
    "selector": lambda c, n: {"best_id": "（模拟：不存在的 id，测试回退逻辑）", "rationale": "模拟"},
    "ablation_planner": lambda c, n: {"plans": [
        {"id": "A1", "kind": "remove", "component": "模拟组件", "description": "模拟", "claim_tested": "模拟",
         "expected_if_claim_holds": "模拟"},
        {"id": "A2", "kind": "intervention", "component": "中间量", "description": "模拟", "claim_tested": "模拟",
         "expected_if_claim_holds": "模拟"}]},
    "ablation_coder": _runs("A"),
    "ablation_critic": lambda c, n: {"verdict": "refine" if n == 0 else "good", "feedback": "模拟",
                                     "attribution": "模拟"},
    "result_compare": lambda c, n: {"winner": "old", "rationale": "模拟"},
    "drafter": _write_paper,
    "reviewer": lambda c, n: {"score": 6 if n == 0 else 8, "confidence": 3, "summary": "模拟", "strengths": ["模拟"],
                              "weaknesses": ["模拟"], "questions": ["模拟"]},
    "rebuttal_planner": lambda c, n: {"tasks": [{"id": "R1", "concern": "模拟", "experiment": "模拟",
                                                 "success_criterion": "模拟"}]},
    "rebuttal_coder": _runs("R"),
    "enhancer": _enhance,
    "meta_reviewer": lambda c, n: {"decision": "accept", "critique": "模拟", "key_weakness": "模拟"},
    "spec_auditor": lambda c, n: {"violation": False, "issues": []},
    "alignment_auditor": lambda c, n: {"aligned": True, "discrepancies": []},
    "doctor": lambda c, n: _doctor(c),
}


def _doctor(call) -> dict:
    if call.mode != "code":
        return {"ok": True, "echo": "autosci"}
    (Path(call.cwd) / "hello.py").write_text("print('autosci-ok')\n", encoding="utf-8")
    return {"ok": True, "echo": "autosci-ok"}


def mock_output(call, n: int, script: dict) -> dict:
    s = script.get(call.name)
    if callable(s):
        r = s(call, n)
        if r is not None:
            return r
    elif isinstance(s, list) and s:
        return s[min(n, len(s) - 1)]
    elif isinstance(s, dict):
        return s
    return DEFAULTS[call.name](call, n)
