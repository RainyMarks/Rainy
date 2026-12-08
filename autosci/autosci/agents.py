"""智能体清单：每个智能体的工作模式（text 只读 / code 可写可执行）、模型档位和结构化输出格式。

提示词在 autosci/prompts/<名字>.md，用 $变量 占位。
"""
from __future__ import annotations

S = {"type": "string"}
SA = {"type": "array", "items": S}
B = {"type": "boolean"}


def obj(props: dict, required: list | None = None) -> dict:
    return {"type": "object", "properties": props, "required": required or list(props)}


def enum(*vals) -> dict:
    return {"type": "string", "enum": list(vals)}


IDEA = obj({
    "title": S,
    "claim": S,                   # 一句话主张
    "assumption_challenged": S,   # 推翻或修正的默认假设
    "mechanism": S,               # 这个干预为什么会改变可观察的结果
    "method": S,                  # 实现要点
    "addresses": SA,              # 针对哪些局限（id）
    "expected_effect": S,
    "falsification": S,           # 什么结果会证伪它
    "search_queries": SA,         # 查新用的英文检索式（2 条）
})
EVOLVED_IDEA = obj({**IDEA["properties"], "parent_ids": SA})
CODER_OUT = obj({"status": enum("ok", "failed", "infeasible"), "summary": S, "changes": SA,
                 "notes_for_critic": S})
RUNS_OUT = obj({"runs": {"type": "array", "items": obj({"id": S, "cmd": S, "metrics_file": S, "description": S})},
                "summary": S})
WRITER_OUT = obj({"status": enum("ok", "failed"), "summary": S, "main_file": S})
CRITIC_OUT = obj({"verdict": enum("good", "bad", "engineer"), "feedback": S, "analysis": S})

AGENTS: dict = {
    # §3.1 局限与种子想法
    "baseline_coder": dict(mode="code", role="code", schema=obj({
        "status": enum("ok", "failed"), "subset_cmd": S, "full_cmd": S, "metrics_file": S,
        "primary_metric": S, "higher_is_better": B, "protected": SA,
        "sota_reported": {"type": "array", "items": obj({"metric": S, "value": {"type": "number"}, "source": S})},
        "subset_description": S, "notes": S})),
    "diagnostician": dict(mode="code", role="code", schema=obj({
        "summary": S, "report_file": S,
        "failure_conditions": {"type": "array", "items": obj({"condition": S, "evidence": S, "magnitude": S})}})),
    "limitation_extractor": dict(mode="text", role="text", schema=obj({
        "limitations": {"type": "array", "items": obj({"id": S, "title": S, "description": S, "evidence": S,
                                                        "actionable": B})}})),
    "limitation_verifier": dict(mode="text", role="review", schema=obj({
        "verdict": enum("accept", "refine"), "missing": SA, "feedback": S})),
    "idea_generator": dict(mode="text", role="text", schema=obj({"ideas": {"type": "array", "items": IDEA}})),
    "novelty_checker": dict(mode="text", role="review", web=True, schema=obj({
        "novelty_score": {"type": "number"}, "closest_work": S, "overlap": S,
        "verdict": enum("novel", "incremental", "duplicate")})),
    # §3.2 子集 → 全集
    "subset_coder": dict(mode="code", role="code", schema=CODER_OUT),
    "subset_critic": dict(mode="text", role="review", schema=CRITIC_OUT),
    "fullset_coder": dict(mode="code", role="code", schema=CODER_OUT),
    "fullset_critic": dict(mode="text", role="review", schema=CRITIC_OUT),
    "engineer": dict(mode="code", role="code", schema=CODER_OUT),
    # §3.3 想法进化与选择
    "idea_evolver": dict(mode="text", role="text", schema=obj({"ideas": {"type": "array", "items": EVOLVED_IDEA}})),
    "selector": dict(mode="text", role="review", schema=obj({"best_id": S, "rationale": S})),
    # §3.4 消融（含机制干预实验）
    "ablation_planner": dict(mode="text", role="text", schema=obj({"plans": {"type": "array", "items": obj({
        "id": S, "kind": enum("remove", "replace", "intervention", "sensitivity"), "component": S,
        "description": S, "claim_tested": S, "expected_if_claim_holds": S})}})),
    "ablation_coder": dict(mode="code", role="code", schema=RUNS_OUT),
    "ablation_critic": dict(mode="text", role="review", schema=obj({
        "verdict": enum("good", "refine"), "feedback": S, "attribution": S})),
    "result_compare": dict(mode="text", role="review", schema=obj({"winner": enum("new", "old"), "rationale": S})),
    # §3.5 写作与模拟审稿
    "drafter": dict(mode="code", role="code", schema=WRITER_OUT),
    "reviewer": dict(mode="text", role="review", schema=obj({
        "score": {"type": "integer", "minimum": 1, "maximum": 10}, "confidence": {"type": "integer"},
        "summary": S, "strengths": SA, "weaknesses": SA, "questions": SA})),
    "rebuttal_planner": dict(mode="text", role="text", schema=obj({"tasks": {"type": "array", "items": obj({
        "id": S, "concern": S, "experiment": S, "success_criterion": S})}})),
    "rebuttal_coder": dict(mode="code", role="code", schema=RUNS_OUT),
    "enhancer": dict(mode="code", role="code", schema=WRITER_OUT),
    # §3.6 元审稿
    "meta_reviewer": dict(mode="text", role="review", schema=obj({
        "decision": enum("accept", "refine"), "critique": S, "key_weakness": S})),
    # 完整性审计
    "spec_auditor": dict(mode="text", role="review", schema=obj({"violation": B, "issues": SA})),
    "alignment_auditor": dict(mode="text", role="review", schema=obj({"aligned": B, "discrepancies": SA})),
}
