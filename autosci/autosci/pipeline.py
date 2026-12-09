"""六阶段主流程（对应 ScientistTwo 论文 §3.1-§3.6 和附录 A.2）。

每次智能体调用和每次评测都以唯一的键存进 state.json；中断后重跑，已完成的步骤直接取存档，
循环按存档结果确定性地走到断点处继续。
"""
from __future__ import annotations

import json
import re
import shutil
import subprocess
from pathlib import Path
from string import Template

from .agents import AGENTS
from .config import available, model_for, use_rainy_default
from .integrity import (BASE_TAG, check_protected, clone_workspace, commit, diff_vs_baseline,
                        init_workspace, restore_protected, snapshot, tag, verify_references)
from .llm import AgentCall, AgentFailed, BudgetExceeded, make_backend
from .runner import make_runner
from .state import Paused, RunState

PROMPTS = Path(__file__).parent / "prompts"
FINAL_STATUSES = ("good", "bad", "violation", "duplicate")


class Stop(Exception):
    """按规则提前结束（例如基线跑不通、没有任何想法超越基线）。"""


def jdump(obj) -> str:
    return json.dumps(obj, ensure_ascii=False, indent=2)


def fmt(v) -> str:
    if v is None:
        return "—"
    return f"{v:.4f}" if isinstance(v, float) else str(v)


def slug(s: str) -> str:
    return re.sub(r"[^A-Za-z0-9_.-]+", "_", str(s))[:80]


class Pipeline:
    def __init__(self, cfg: dict, run_dir: Path, backend=None, runner=None):
        self.cfg = cfg
        self.run_dir = Path(run_dir).resolve()
        self.state = RunState(self.run_dir)
        self.art = self.run_dir / "artifacts"
        self.wsdir = self.run_dir / "ws"
        self.calls_dir = self.run_dir / "calls"
        for d in (self.art, self.wsdir, self.calls_dir):
            d.mkdir(parents=True, exist_ok=True)
        self.backend = backend or make_backend(cfg)
        self.runner = runner or make_runner(cfg, self.run_dir.name)
        self.L = cfg["loop"]
        self.seq = len(list(self.calls_dir.glob("*.prompt.md")))
        self.warned: set = set()
        self.state.info.setdefault("task", cfg["task"]["name"])
        # 续跑时去掉上次的结束状态，面板才不会把正在跑的运行显示成已暂停
        self.state.data.pop("result", None)
        self.state.save()

    # ================= 基础工具 =================
    def ws(self, name: str) -> Path:
        return self.wsdir / name

    @property
    def info(self) -> dict:
        return self.state.info

    @property
    def ideas(self) -> dict:
        return self.state.ideas

    @property
    def contract(self) -> dict:
        return self.info.get("contract") or {}

    def write(self, name: str, obj) -> Path:
        p = self.art / name
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(obj if isinstance(obj, str) else jdump(obj), encoding="utf-8")
        return p

    def art_or_none(self, name: str) -> str:
        p = self.art / name
        return str(p) if p.exists() else "（无）"

    def compute_note(self) -> str:
        c = self.cfg["compute"]
        if c["runner"] == "serverhub":
            sh, srv = c["serverhub"], c["server"]
            parent = f"{c['remote_root'].rstrip('/')}/{self.run_dir.name}"
            note = (f"实验在服务器 `{srv}`（Linux）上运行。系统评测时会把整个工作区上传到远端 `~/{parent}/<工作区目录名>`，"
                    f"在那里用 bash 执行评测命令，再取回指标文件。所以命令必须能在服务器上运行，路径用相对工作区的路径。\n"
                    f"你自己调试时也用 serverhub 命令行（本机）：\n"
                    f"- 上传：`\"{sh}\" push {srv} <工作区路径> {parent}`\n"
                    f"- 后台跑：`\"{sh}\" job start {srv} \"<命令>\" --cwd {parent}/<工作区目录名> --gpus auto`（超过几分钟的命令一律这样跑，不要 run 加 nohup）\n"
                    f"- 查看：`\"{sh}\" job ls {srv} --json`、`\"{sh}\" job logs {srv} <任务号> --tail 50`\n"
                    f"- 短命令：`\"{sh}\" run {srv} \"<命令>\"`；取回：`\"{sh}\" pull {srv} <远端路径> <本地目录>`\n"
                    f"服务器连不上时不要启动隧道程序、不要改网络设置，直接报告失败。共用服务器只用空闲的卡。")
        else:
            note = ("实验在本机运行（Windows）。系统用 Git Bash 在工作区根目录执行评测命令，"
                    "所以命令要能在 bash 里运行（例如 `python run.py --subset`）。")
        extra = c.get("remote_note") or ""
        return note + (f"\n补充说明：{extra}" if extra else "")

    def base_vars(self) -> dict:
        c = self.contract or self.cfg["eval"]
        hib = c.get("higher_is_better", True)
        return {
            "problem_file": str(self.art / "problem.md"),
            "paper_file": self.art_or_none("paper.md"),
            "diagnosis_file": self.art_or_none("diagnosis.md"),
            "limitations_file": self.art_or_none("limitations.json"),
            "baseline_metrics_file": self.art_or_none("baseline_metrics.json"),
            **self.hints(),
            "venue": self.cfg["task"]["venue"],
            "data_note": self.cfg["task"].get("data_note") or "（未说明）",
            "subset_cmd": c.get("subset_cmd") or "（待基线复现智能体确定）",
            "full_cmd": c.get("full_cmd") or "（待基线复现智能体确定）",
            "metrics_file": c.get("metrics_file") or "results/metrics.json",
            "primary_metric": c.get("primary_metric") or "（待定）",
            "direction": "越高越好" if hib else "越低越好",
            "protected": ", ".join(c.get("protected") or []) or "（基线复现后确定）",
            "subset_description": c.get("subset_description") or "",
            "compute_note": self.compute_note(),
        }

    def hints(self) -> dict:
        """外部工具有就引用，没有就换成通用说法（发布给别人时这些工具不一定存在）。"""
        P = self.cfg["paths"]
        sk = P.get("skills_dir") or ""
        has = available(sk)
        bib = P.get("fetch_bibtex") or ""
        return {
            "skills_hint": (f"- 详细做法见：`{sk}/research-ideation/SKILL.md`、`{sk}/experiments/SKILL.md`、"
                            f"`{sk}/paper-writing/SKILL.md`，需要时读。") if has else "",
            "ideation_hint": f"（详细做法见 `{sk}/research-ideation/SKILL.md`）" if has else "",
            "writing_hint": f"按 `{sk}/paper-writing/SKILL.md` 的做法写。" if has else "",
            "bib_hint": (f"BibTeX 用 `python -X utf8 \"{bib}\" \"<标题或 DOI 或 arXiv ID>\"` 获取，不要凭记忆编写条目；"
                         "查不到的不引用。") if available(bib) else
                        ("BibTeX 从 Crossref、arXiv、OpenReview 或出版方页面获取，不要凭记忆编写条目；查不到的不引用。"),
        }

    def render(self, name: str, **vars) -> str:
        text = (PROMPTS / f"{name}.md").read_text(encoding="utf-8")
        merged = {**self.base_vars(), **{k: str(v) for k, v in vars.items()}}
        return Template(text).safe_substitute(merged)

    # ================= 智能体调用 =================
    def call(self, agent: str, key: str, *, cwd: Path | None = None, add_dirs=(), commit_ws: Path | None = None,
             **vars) -> dict:
        return self.state.step(f"call:{key}", lambda: self._invoke(agent, key, cwd, add_dirs, commit_ws, vars))

    def _invoke(self, agent, key, cwd, add_dirs, commit_ws, vars) -> dict:
        spec = AGENTS[agent]
        role, mode = spec["role"], spec["mode"]
        self.state.check_control()
        max_usd, max_tokens = self.check_budget(role)
        prompt = self.render(agent, **vars)
        common_text = self.render("_common")
        (self.run_dir / "common_prompt.md").write_text(common_text, encoding="utf-8")
        cwd = Path(cwd or self.run_dir)
        dirs = []
        for d in (*add_dirs, self.run_dir, self.cfg["paths"]["skills_dir"], self.cfg["task"]["dir"]):
            if d and Path(d).exists() and Path(d).resolve() != cwd.resolve() and str(d) not in dirs:
                dirs.append(str(d))
        self.seq += 1
        stem = f"{self.seq:04d}_{agent}"
        (self.calls_dir / f"{stem}.prompt.md").write_text(prompt, encoding="utf-8")
        call = AgentCall(name=agent, prompt=prompt, mode=mode, role=role, model=model_for(self.cfg, agent, role),
                         cwd=cwd, add_dirs=dirs, schema=spec["schema"], max_usd=max_usd, max_tokens=max_tokens,
                         max_steps=int((self.cfg["backend"].get("max_steps") or {}).get(role) or 0),
                         web=bool(spec.get("web")),
                         timeout=int(self.cfg["timeouts"][role]), effort=self.cfg["effort"].get(role, ""),
                         system=common_text)
        self.state.event("call_start", key=key, agent=agent, mode=mode, model=call.model, stem=stem)
        last = ""
        res = None
        for attempt in range(int(self.cfg["backend"]["retries"]) + 1):
            if attempt:
                # 重试前也看暂停请求：暂停时这一步没有记成完成，续跑会从头重做这次调用，不算失败
                self.state.check_control()
            self.state.log(f"→ {agent}（{key}）" + (f" 第 {attempt} 次重试" if attempt else ""))
            res = self.backend.run(call)
            self.state.record_call({"key": key, "agent": agent, "model": call.model, "cost_usd": res.cost_usd,
                                    "usage": res.usage, "seconds": round(res.seconds, 1), "is_error": res.is_error,
                                    "stop_reason": res.stop_reason, "session_id": res.session_id,
                                    "transcript": res.transcript, "steps": res.steps, "warnings": res.warnings,
                                    "stem": stem})
            for w in res.warnings:
                # 同一个模型每次调用都会带同样的提醒，日志里只写第一次；账本里每次都有
                if w not in self.warned:
                    self.warned.add(w)
                    self.state.log(f"  后端提醒：{w}")
            if not res.is_error and isinstance(res.output, dict):
                break
            last = res.text[-800:]
            self.state.log(f"  {agent} 未返回有效结果：{last[:300]}")
            self.check_budget(role)
        else:
            raise AgentFailed(f"{agent}（{key}）连续失败：{last}")
        (self.calls_dir / f"{stem}.json").write_text(
            jdump({"key": key, "output": res.output, "text": res.text, "cost_usd": res.cost_usd}), encoding="utf-8")
        if commit_ws is not None:
            commit(Path(commit_ws), f"{agent}: {key}")
        cost = f"{res.cost_usd:.2f} 美元" if res.cost_usd is not None else "价格未知"
        self.state.log(f"  完成，本次 {cost}，累计 {self.state.spent_usd():.2f} 美元 / "
                       f"{self.state.spent_tokens() / 1e6:.2f}M 等效 token")
        self.state.event("call_end", key=key, agent=agent, stem=stem, cost_usd=res.cost_usd, usage=res.usage,
                         session_id=res.session_id, transcript=res.transcript, steps=res.steps,
                         warnings=res.warnings, seconds=round(res.seconds, 1))
        return res.output

    def check_budget(self, role: str) -> tuple:
        """超出总预算就抛 BudgetExceeded；否则返回本次调用的美元和 token 上限。"""
        bud = self.cfg["budget"]
        tot_usd, tot_tok = float(bud.get("total_usd") or 0), float(bud.get("total_tokens") or 0)
        spent_usd, spent_tok = self.state.spent_usd(), self.state.spent_tokens()
        if tot_usd and spent_usd >= tot_usd:
            raise BudgetExceeded(f"已花费 {spent_usd:.2f} 美元，达到预算上限 {tot_usd} 美元")
        if tot_tok and spent_tok >= tot_tok:
            raise BudgetExceeded(f"已用 {spent_tok:.0f} 等效 token，达到上限 {tot_tok:.0f}")
        per_usd = float(bud["per_call_usd"].get(role) or 0)
        max_usd = max(0.5, min(per_usd, tot_usd - spent_usd)) if (per_usd and tot_usd) else (per_usd or 0.0)
        per_tok = int((bud.get("per_call_tokens") or {}).get(role) or 0)
        max_tok = int(min(per_tok, tot_tok - spent_tok)) if (per_tok and tot_tok) else per_tok
        return max_usd, max_tok

    # ================= 评测（系统自己跑） =================
    def evaluate(self, ws: Path, key: str, which: str = "subset", cmd: str | None = None,
                 metrics_file: str | None = None) -> dict:
        def do():
            self.state.check_control()
            c = self.contract
            command = cmd or c[f"{which}_cmd"]
            mf = metrics_file or c["metrics_file"]
            snap = self.info.get("protected_hashes") or {}
            pre = check_protected(Path(ws), snap)
            if pre:
                return {"ok": False, "violation": pre, "metrics": None, "log_tail": "", "log_file": ""}
            timeout = int(self.cfg["eval"]["timeout_full" if which == "full" else "timeout_subset"])
            self.state.log(f"  运行评测 {key}：{command}")
            r = self.runner.run(Path(ws), command, mf, timeout, slug(key))
            res = r.brief()
            post = check_protected(Path(ws), snap)
            if post:
                res["ok"] = False
                res["violation"] = post
            logf = self.write(f"eval_logs/{slug(key)}.log", res["log_tail"])
            res["log_file"] = str(logf)
            self.state.log(f"  评测{'成功' if res['ok'] else '失败'}，主指标 = {self.primary(res['metrics'])}"
                           + (f"；违规：{post}" if post else ""))
            self.state.event("eval", key=key, ok=res["ok"], primary=self.primary(res["metrics"]),
                             violation=res.get("violation"), seconds=res.get("seconds"), where=res.get("where"))
            return res
        return self.state.step(f"eval:{key}", do)

    def primary(self, metrics: dict | None):
        if not metrics:
            return None
        pm = self.contract.get("primary_metric", "")
        if pm in metrics:
            return metrics[pm]
        hits = [v for k, v in metrics.items() if k.endswith("/" + pm)]
        return hits[0] if len(hits) == 1 else None

    def metrics_table(self, base: dict | None, new: dict | None) -> str:
        base, new = base or {}, new or {}
        rows = ["| 指标 | 基线 | 本想法 | 差值 |", "|---|---|---|---|"]
        for k in sorted(set(base) | set(new)):
            b, n = base.get(k), new.get(k)
            d = f"{n - b:+.4f}" if isinstance(b, float) and isinstance(n, float) else ""
            rows.append(f"| {k} | {fmt(b)} | {fmt(n)} | {d} |")
        pm = self.contract.get("primary_metric")
        hib = self.contract.get("higher_is_better", True)
        return "\n".join(rows) + f"\n\n主指标：{pm}（{'越高越好' if hib else '越低越好'}）"

    def better(self, a: dict | None, b: dict | None) -> bool:
        """a 的主指标是否优于 b。"""
        pa, pb = self.primary(a), self.primary(b)
        if pa is None:
            return False
        if pb is None:
            return True
        return pa > pb if self.contract.get("higher_is_better", True) else pa < pb

    def finish(self, rec: dict, status: str, reason: str) -> None:
        rec["status"] = status
        rec["reason"] = reason
        self.state.save()
        self.state.event("idea", id=rec["id"], status=status, reason=reason[:300])
        self.state.log(f"  想法 {rec['id']} → {status}：{reason[:200]}")

    # ================= 阶段 0：准备 =================
    def prepare(self) -> None:
        def do():
            t = self.cfg["task"]
            tdir = Path(t["dir"])
            shutil.copy(tdir / t["problem"], self.art / "problem.md")
            paper = (t.get("paper") or "").strip()
            if paper:
                p = tdir / paper
                if p.exists():
                    shutil.copy(p, self.art / "paper.md")
                elif paper.startswith("http") or re.match(r"^\d{4}\.\d{4,5}", paper):
                    self._fetch_paper(paper)
            init_workspace(tdir / t["baseline"], self.ws("baseline"))
            return {"paper": (self.art / "paper.md").exists()}
        self.state.step("prepare", do)

    def _fetch_paper(self, url: str) -> None:
        script = self.cfg["paths"].get("paper_fetch")
        if not available(script or ""):
            from .literature import arxiv_id, fetch_arxiv_text
            if not arxiv_id(url):
                self.state.log(f"内置下载只支持 arXiv，跳过：{url}（可把论文全文存成文本，task.paper 填本地路径）")
                return
            try:
                (self.art / "paper.md").write_text(fetch_arxiv_text(url), encoding="utf-8")
                self.state.log(f"已下载论文：{url}")
            except Exception as e:    # noqa: BLE001 没有论文全文也能继续
                self.state.log(f"论文下载失败，继续（没有论文全文）：{e}")
            return
        if re.match(r"^\d{4}\.\d{4,5}", url):
            url = f"https://arxiv.org/abs/{url}"
        p = subprocess.run([self.cfg["paths"]["python"], "-I", script, url], capture_output=True, text=True,
                           encoding="utf-8", errors="replace", timeout=600)
        m = re.search(r"TEXT_FILE=(.+)", p.stdout)
        if m and Path(m.group(1).strip()).exists():
            shutil.copy(m.group(1).strip(), self.art / "paper.md")
            self.state.log(f"已下载论文：{url}")
        else:
            self.state.log(f"论文下载失败，继续（没有论文全文）：{p.stdout[-300:]}{p.stderr[-300:]}")

    # ================= 阶段 1a：基线复现 =================
    def reproduce_baseline(self) -> None:
        self.state.set_stage("基线复现")
        ws = self.ws("baseline")
        ev = self.cfg["eval"]
        keys = ("subset_cmd", "full_cmd", "metrics_file", "primary_metric", "higher_is_better", "protected")
        given = {k: ev[k] for k in keys if ev.get(k) not in ("", [], None)}
        out = self.call("baseline_coder", "baseline/coder", cwd=ws, commit_ws=ws, ws=ws,
                        eval_given=jdump(given) if given else "（未指定，全部由你决定）")
        if out.get("status") != "ok":
            raise Stop(f"基线复现失败：{out.get('notes')}")
        if "contract" not in self.info:
            contract = {k: out.get(k) for k in keys}
            contract.update(given)
            contract["protected"] = sorted(set(out.get("protected") or []) | set(ev.get("protected") or []))
            contract["sota_reported"] = out.get("sota_reported") or []
            contract["subset_description"] = out.get("subset_description") or ""
            missing = [k for k in ("subset_cmd", "full_cmd", "metrics_file", "primary_metric") if not contract.get(k)]
            if missing:
                raise Stop(f"评测约定不完整，缺少：{missing}")
            self.info["contract"] = contract
            self.state.save()
        sub = None
        for r in range(int(self.L["eng_rounds"]) + 1):
            sub = self.evaluate(ws, f"baseline/subset/{r}", "subset")
            if sub["ok"]:
                break
            if r == int(self.L["eng_rounds"]):
                raise Stop("基线的子集评测跑不通")
            self.call("engineer", f"baseline/fix/{r}", cwd=ws, commit_ws=ws, ws=ws,
                      idea_json="（这是基线本身，不实现新想法，只修好评测命令）", phase="修复基线评测",
                      feedback="系统运行子集命令失败或没有写出指标文件。日志末尾：\n" + sub["log_tail"][-2500:],
                      metrics="（无）", cmd=self.contract["subset_cmd"])
        if "protected_hashes" not in self.info:
            commit(ws, "基线复现完成")
            tag(ws, BASE_TAG)
            self.info["protected_hashes"] = snapshot(ws, self.contract["protected"])
            if not self.info["protected_hashes"]:
                self.state.log("警告：没有任何受保护文件，防刷分检查只能靠审计智能体")
            self.state.save()
        full = self.evaluate(ws, "baseline/full", "full")
        if not full["ok"]:
            raise Stop("基线的全集评测失败，日志见 " + full.get("log_file", ""))
        self.info["baseline"] = {"subset": sub["metrics"], "full": full["metrics"]}
        self.state.save()
        self.write("baseline_metrics.json", {**self.info["baseline"], "sota_reported": self.contract["sota_reported"]})

    # ================= 阶段 1b：实证诊断（在论文流程上新增） =================
    def diagnose(self) -> None:
        if not self.cfg["research"]["empirical_diagnosis"]:
            return
        self.state.set_stage("失败诊断")
        ws = self.ws("diagnosis")
        clone_workspace(self.ws("baseline"), ws)
        in_ws = ws / "analysis" / "diagnosis.md"
        report = self.art / "diagnosis.md"
        out = self.call("diagnostician", "diagnosis", cwd=ws, add_dirs=[self.art], ws=ws,
                        baseline_summary=jdump({"contract": self.contract, "baseline": self.info["baseline"]}),
                        report_path=in_ws)
        if in_ws.exists():
            shutil.copy(in_ws, report)
        if not report.exists():
            self.write("diagnosis.md", f"# 失败诊断\n\n{out.get('summary', '')}\n\n" + "\n".join(
                f"- {c['condition']}：{c['evidence']}（{c['magnitude']}）" for c in out.get("failure_conditions", [])))

    # ================= 阶段 1c：局限 =================
    def find_limitations(self) -> None:
        self.state.set_stage("提取局限")
        lims: list = []
        feedback = "（第一轮，无）"
        for r in range(int(self.L["limitation_rounds"])):
            out = self.call("limitation_extractor", f"lim/extract/{r}",
                            previous=jdump(lims) if lims else "（无）", feedback=feedback)
            for lim in out.get("limitations", []):
                same = next((x for x in lims if x["id"] == lim["id"] or x["title"] == lim["title"]), None)
                if same:
                    same.update(lim)
                else:
                    lims.append(lim)
            self.write("limitations.json", lims)
            v = self.call("limitation_verifier", f"lim/verify/{r}")
            if v.get("verdict") == "accept":
                break
            feedback = v.get("feedback", "") + "\n应补充：\n- " + "\n- ".join(v.get("missing", []))
        self.info["n_limitations"] = len(lims)
        self.state.save()

    # ================= 阶段 1d：种子想法 =================
    def _add_ideas(self, items: list, origin: str, prefix: str) -> list:
        ids = []
        for j, idea in enumerate(items):
            iid = f"{prefix}{j + 1}"
            self.ideas.setdefault(iid, {"id": iid, "origin": origin, "parents": idea.get("parent_ids", []),
                                        "idea": idea, "status": "pending", "novelty": None})
            ids.append(iid)
        self.state.save()
        return ids

    def check_novelty(self, iid: str) -> None:
        rec = self.ideas[iid]
        if rec.get("novelty"):
            return
        search_file = self.art / "novelty" / f"{iid}.txt"

        def search():
            script = self.cfg["paths"].get("search_papers")
            lit = self.cfg["literature"]
            queries = (rec["idea"].get("search_queries") or [rec["idea"]["title"]])[:2]
            parts = []
            if script and Path(script).exists():
                for q in queries:
                    for sub in ("search", "arxiv"):
                        args = [self.cfg["paths"]["python"], "-X", "utf8", script, sub, q, "--limit", "5", "--abstract"]
                        if sub == "search":
                            args += ["--since", "2021"]
                        try:
                            p = subprocess.run(args, capture_output=True, text=True, encoding="utf-8",
                                               errors="replace", timeout=180)
                            parts.append(f"## {sub}: {q}\n{p.stdout or p.stderr}")
                        except subprocess.TimeoutExpired:
                            parts.append(f"## {sub}: {q}\n（检索超时）")
            elif lit.get("enabled", True):
                from .literature import search_text
                parts.append(search_text(queries, int(lit.get("limit", 5)), int(lit.get("since", 0))))
            else:
                parts.append("（文献检索已关闭，只能凭已有知识和联网工具判断）")
            search_file.parent.mkdir(parents=True, exist_ok=True)
            search_file.write_text("\n\n".join(parts), encoding="utf-8")
            return str(search_file)

        self.state.step(f"search:{iid}", search)
        out = self.call("novelty_checker", f"novelty/{iid}", idea_json=jdump(rec["idea"]), search_file=search_file)
        rec["novelty"] = out
        if out.get("verdict") == "duplicate":
            rec["status"] = "duplicate"
        self.state.save()

    def generate_seed_ideas(self) -> None:
        self.state.set_stage("生成种子想法")
        n_seed = int(self.L["n_seed"])
        out = self.call("idea_generator", "ideas/gen/0", existing="（无）", n=1,
                        mode_note="先提出 1 个最直接针对核心局限的想法。")
        seeds = self._add_ideas(out.get("ideas", [])[:1], "seed", "S0_")
        i = 1
        while len(seeds) < n_seed and i <= 2 * n_seed:
            k = min(3, n_seed - len(seeds))
            titles = "\n".join(f"- {self.ideas[s]['idea']['title']}：{self.ideas[s]['idea']['claim']}" for s in seeds)
            out = self.call("idea_generator", f"ideas/gen/{i}", existing=titles, n=k,
                            mode_note=f"再提出 {k} 个与已有想法机制不同、新颖性更高的想法。")
            seeds += self._add_ideas(out.get("ideas", [])[:k], "seed", f"S{i}_")
            i += 1
        for s in seeds:
            self.check_novelty(s)

    # ================= 阶段 2：子集 → 全集（ACoder） =================
    def implement_idea(self, iid: str) -> None:
        rec = self.ideas[iid]
        if rec["status"] in FINAL_STATUSES:
            return
        ws = self.ws(f"idea_{iid}")
        clone_workspace(self.ws("baseline"), ws)
        rec["ws"] = str(ws)
        self.state.log(f"【想法 {iid}】{rec['idea']['title']}")
        idea_json = jdump(rec["idea"])
        out = self.call("subset_coder", f"idea/{iid}/subset_coder", cwd=ws, commit_ws=ws, ws=ws, idea_json=idea_json,
                        baseline_metrics=jdump(self.info["baseline"]["subset"]))
        if out.get("status") != "ok":
            return self.finish(rec, "bad", f"实现失败（{out.get('status')}）：{out.get('summary', '')}")
        if self.critic_loop(iid, ws, "subset", out.get("notes_for_critic", "")) != "good":
            return
        out = self.call("fullset_coder", f"idea/{iid}/fullset_coder", cwd=ws, commit_ws=ws, ws=ws, idea_json=idea_json,
                        subset_summary=jdump({"metrics": rec.get("subset"), "feedback": rec.get("feedback")}))
        if out.get("status") != "ok":
            return self.finish(rec, "bad", f"全集实现失败：{out.get('summary', '')}")
        self.critic_loop(iid, ws, "full", out.get("notes_for_critic", ""))

    def critic_loop(self, iid: str, ws: Path, which: str, notes: str) -> str:
        rec = self.ideas[iid]
        base = self.info["baseline"][which]
        R = int(self.L["eng_rounds"])
        critic = "subset_critic" if which == "subset" else "fullset_critic"
        for r in range(R + 1):
            res = self.evaluate(ws, f"idea/{iid}/{which}/{r}", which)
            if res.get("violation"):
                restore_protected(ws, self.info["protected_hashes"])
                commit(ws, "恢复受保护文件")
                self.finish(rec, "violation", "违反评测规范：" + "；".join(res["violation"]))
                return "bad"
            rec[which] = res["metrics"]
            diff_file = self.write(f"diffs/{iid}_{which}_{r}.diff", diff_vs_baseline(ws))
            if not res["ok"]:
                verdict = {"verdict": "engineer", "analysis": "评测失败",
                           "feedback": "评测命令运行失败或没有写出指标文件，先修好。日志末尾：\n" + res["log_tail"][-2500:]}
            else:
                verdict = self.call(critic, f"idea/{iid}/{critic}/{r}", idea_json=jdump(rec["idea"]),
                                    baseline_metrics=jdump(base), idea_metrics=self.metrics_table(base, res["metrics"]),
                                    log_file=res["log_file"], diff_file=diff_file, coder_notes=notes or "（无）",
                                    round=r + 1, max_rounds=R, sota_reported=jdump(self.contract.get("sota_reported")))
            rec["feedback"] = verdict.get("feedback", "")
            self.state.save()
            v = verdict.get("verdict")
            if v == "good":
                if which == "full":
                    self.finish(rec, "good", verdict.get("analysis", ""))
                return "good"
            if v == "bad" or r == R:
                why = "评审判定不可行" if v == "bad" else f"{R} 轮工程改进后仍未达标"
                self.finish(rec, "bad", f"{which} 阶段{why}：{verdict.get('feedback', '')}")
                return "bad"
            out = self.call("engineer", f"idea/{iid}/{which}_eng/{r}", cwd=ws, commit_ws=ws, ws=ws,
                            idea_json=jdump(rec["idea"]), phase="子集实验" if which == "subset" else "全集实验",
                            feedback=verdict.get("feedback", ""), metrics=self.metrics_table(base, res["metrics"]),
                            cmd=self.contract[f"{which}_cmd"])
            notes = out.get("notes_for_critic", "")
        return "bad"

    # ================= 阶段 3：进化与选择 =================
    def write_traces(self) -> Path:
        traces = []
        for rec in self.ideas.values():
            if rec["status"] in ("pending", "duplicate"):
                continue
            traces.append({"id": rec["id"], "origin": rec["origin"], "parents": rec.get("parents"),
                           "title": rec["idea"]["title"], "claim": rec["idea"]["claim"],
                           "mechanism": rec["idea"]["mechanism"], "status": rec["status"],
                           "reason": rec.get("reason", ""), "last_feedback": rec.get("feedback", ""),
                           "subset_primary": self.primary(rec.get("subset")),
                           "full_primary": self.primary(rec.get("full")),
                           "novelty": (rec.get("novelty") or {}).get("novelty_score")})
        return self.write("traces.json", {"baseline": self.info["baseline"], "primary_metric":
                                          self.contract.get("primary_metric"), "ideas": traces})

    def explore_ideas(self) -> None:
        self.state.set_stage("想法实验与进化")
        seeds = sorted([i for i, r in self.ideas.items() if r["origin"] == "seed" and r["status"] != "duplicate"],
                       key=lambda i: -float((self.ideas[i].get("novelty") or {}).get("novelty_score") or 0))
        queue = iter(seeds)

        def take(n):
            return [x for _, x in zip(range(n), queue)]

        for k in range(int(self.L["idea_rounds"])):
            if k == 0:
                cands = take(int(self.L["n0"]))
            else:
                traces = self.write_traces()
                out = self.call("idea_evolver", f"evolve/{k}", traces_file=traces, n=1)
                new = self._add_ideas(out.get("ideas", [])[:1], "evolved", f"E{k}_")
                for nid in new:
                    self.check_novelty(nid)
                cands = [n for n in new if self.ideas[n]["status"] != "duplicate"] + take(1)
            self.state.log(f"第 {k} 轮想法实验：{cands}")
            if not cands:
                break
            for cid in cands:
                self.implement_idea(cid)
            goods = [i for i, r in self.ideas.items() if r["status"] == "good"]
            if len(goods) >= int(self.L["success_target"]):
                break
        self.write_traces()
        goods = [i for i, r in self.ideas.items() if r["status"] == "good"]
        if not goods:
            raise Stop("所有想法都没能在全集上超越基线")
        if len(goods) == 1:
            best = goods[0]
        else:
            cands = [{"id": g, "idea": self.ideas[g]["idea"], "full_metrics": self.ideas[g].get("full"),
                      "diff_lines": diff_vs_baseline(Path(self.ideas[g]["ws"])).count("\n")} for g in goods]
            out = self.call("selector", "select", candidates_file=self.write("candidates.json", cands),
                            baseline_metrics=jdump(self.info["baseline"]["full"]))
            best = out.get("best_id") if out.get("best_id") in goods else None
            if best is None:
                best = goods[0]
                for g in goods[1:]:
                    if self.better(self.ideas[g].get("full"), self.ideas[best].get("full")):
                        best = g
        if "best" not in self.info:
            self.info["best"] = {"id": best, "ws": self.ideas[best]["ws"], "metrics": self.ideas[best]["full"]}
            self.state.save()
        self.state.log(f"最佳想法：{best}")

    # ================= 改进当前最佳（消融驱动 / 元审稿驱动共用） =================
    def refine_best(self, feedback: str, phase: str, key: str) -> str | None:
        best = self.info["best"]
        nid = f"{best['id']}~{slug(key)}"
        rec = self.ideas.get(nid)
        if rec and rec["status"] in FINAL_STATUSES:
            return nid if rec["status"] == "good" and self.info["best"]["id"] == nid else None
        ws = self.ws(f"idea_{slug(nid)}")
        clone_workspace(Path(best["ws"]), ws)
        parent = self.ideas[best["id"]]
        rec = self.ideas.setdefault(nid, {"id": nid, "origin": "refined", "parents": [best["id"]],
                                          "idea": dict(parent["idea"]), "status": "pending", "ws": str(ws)})
        self.state.save()
        out = self.call("engineer", f"refine/{key}", cwd=ws, commit_ws=ws, ws=ws, idea_json=jdump(rec["idea"]),
                        phase=phase, feedback=feedback, metrics=jdump(best["metrics"]), cmd=self.contract["full_cmd"])
        res = self.evaluate(ws, f"refine/{key}/full", "full")
        if res.get("violation") or not res["ok"]:
            self.finish(rec, "violation" if res.get("violation") else "bad", "改进版评测失败或违规")
            return None
        rec["full"] = res["metrics"]
        rec["idea"]["refinement_note"] = out.get("summary", "")
        cmp = self.call("result_compare", f"refine/{key}/compare",
                        old=jdump({"idea": parent["idea"], "metrics": best["metrics"]}),
                        new=jdump({"changes": out.get("summary", ""), "metrics": res["metrics"]}))
        if cmp.get("winner") == "new":
            self.finish(rec, "good", cmp.get("rationale", ""))
            self.info["best"] = {"id": nid, "ws": str(ws), "metrics": res["metrics"]}
            self.state.save()
            return nid
        self.finish(rec, "bad", "改进版不优于原版：" + cmp.get("rationale", ""))
        return None

    # ================= 阶段 4：消融与机制实验 =================
    def run_ablation(self, key: str) -> dict:
        best = self.info["best"]
        ws = Path(best["ws"])
        rec = self.ideas[best["id"]]
        diff_file = self.write(f"diffs/best_{slug(key)}.diff", diff_vs_baseline(ws))
        mech = ("- intervention：针对方法的每条解释性论断（“因为它改变了 X，所以有效”），单独操纵 X"
                "（人为注入或去除 X，其他不变），看性能是否随之变化。至少安排 1-2 个这样的实验。"
                if self.cfg["research"]["mechanism_experiments"] else "")
        plans = self.call("ablation_planner", f"abl/{key}/plan", idea_json=jdump(rec["idea"]),
                          metrics=jdump(best["metrics"]), diff_file=diff_file, n_plans=6, mechanism_note=mech)
        plans_file = self.write(f"ablation_plans_{slug(key)}.json", plans)
        runs = self.call("ablation_coder", f"abl/{key}/code", cwd=ws, commit_ws=ws, ws=ws, plans_file=plans_file)
        table = {"primary_metric": self.contract.get("primary_metric"), "full_method": best["metrics"],
                 "baseline": self.info["baseline"]["full"], "variants": []}
        for run in runs.get("runs", []):
            res = self.evaluate(ws, f"abl/{key}/run/{slug(run['id'])}", "full", cmd=run["cmd"],
                                metrics_file=run["metrics_file"])
            if res.get("violation"):
                restore_protected(ws, self.info["protected_hashes"])
                commit(ws, "恢复受保护文件")
            plan = next((p for p in plans.get("plans", []) if p["id"] == run["id"]), {})
            table["variants"].append({"id": run["id"], "plan": plan, "description": run.get("description"),
                                      "ok": res["ok"], "violation": res.get("violation"), "metrics": res["metrics"],
                                      "log_tail": (res.get("log_tail") or "")[-600:]})
        table_file = self.write(f"ablation_{slug(key)}.json", table)
        verdict = self.call("ablation_critic", f"abl/{key}/critic", idea_json=jdump(rec["idea"]), table_file=table_file)
        self.info["ablation_file"] = str(table_file)
        self.info["attribution"] = verdict.get("attribution", "")
        self.state.save()
        return verdict

    def ablation_stage(self, prefix: str) -> None:
        self.state.set_stage("消融与机制实验")
        t, refines = 0, 0
        while True:
            verdict = self.run_ablation(f"{prefix}{t}")
            self.state.log(f"消融评审：{verdict.get('verdict')}")
            if verdict.get("verdict") == "good" or refines >= int(self.L["ablation_refine"]):
                break
            new = self.refine_best(verdict.get("feedback", ""), "消融驱动的方法改进", f"{prefix}abl{refines}")
            refines += 1
            if not new:
                break
            t += 1

    # ================= 阶段 5：写作、模拟审稿与反驳 =================
    def write_and_review(self, v: int) -> tuple:
        self.state.set_stage(f"写论文与模拟审稿（第 {v} 版）")
        best = self.info["best"]
        ws = Path(best["ws"])
        rec = self.ideas[best["id"]]
        pdir = self.run_dir / f"paper_v{v}"
        pdir.mkdir(exist_ok=True)
        best_file = self.write(f"best_idea_v{v}.json", {"id": best["id"], "idea": rec["idea"],
                                                         "attribution": self.info.get("attribution", "")})
        main_file = self.write(f"main_results_v{v}.json", {
            "primary_metric": self.contract.get("primary_metric"),
            "higher_is_better": self.contract.get("higher_is_better", True),
            "baseline_reproduced": self.info["baseline"]["full"], "ours": best["metrics"],
            "sota_reported_in_paper": self.contract.get("sota_reported")})
        diff_file = self.write(f"diffs/paper_v{v}.diff", diff_vs_baseline(ws))
        know = ("- 贡献列表除了“提出方法 X 并且有效”，还要写知识层面的发现：问题有什么性质、方法的收益体现在哪里、"
                "它本质上在起什么作用。每条发现都对应正文里的一个实验（尤其是干预实验）。"
                if self.cfg["research"]["knowledge_findings"] else "")
        dirs = [ws, self.art]
        self.call("drafter", f"paper/{v}/draft", cwd=pdir, add_dirs=dirs, paper_dir=pdir, best_file=best_file,
                  best_ws=ws, diff_file=diff_file, main_results_file=main_file,
                  ablation_file=self.info.get("ablation_file", "（无）"), knowledge_note=know)
        reviews = []
        for r in range(int(self.L["review_rounds"]) + 1):
            rev = self.call("reviewer", f"paper/{v}/review/{r}", paper_dir=pdir)
            reviews.append(rev)
            self.write(f"reviews_v{v}.json", reviews)
            self.state.log(f"审稿第 {r} 轮：{rev.get('score')} 分")
            if int(rev.get("score", 0)) >= int(self.L["accept_score"]) or r == int(self.L["review_rounds"]):
                break
            review_file = self.write(f"review_v{v}_{r}.json", rev)
            tasks = self.call("rebuttal_planner", f"paper/{v}/rebuttal_plan/{r}", review_file=review_file,
                              paper_dir=pdir, best_ws=ws, n_tasks=4)
            tasks_file = self.write(f"rebuttal_tasks_v{v}_{r}.json", tasks)
            runs = self.call("rebuttal_coder", f"paper/{v}/rebuttal_code/{r}", cwd=ws, commit_ws=ws, ws=ws,
                             tasks_file=tasks_file)
            supp = []
            for run in runs.get("runs", []):
                res = self.evaluate(ws, f"paper/{v}/rebuttal_run/{r}/{slug(run['id'])}", "full",
                                    cmd=run["cmd"], metrics_file=run["metrics_file"])
                if res.get("violation"):
                    restore_protected(ws, self.info["protected_hashes"])
                    commit(ws, "恢复受保护文件")
                supp.append({"id": run["id"], "description": run.get("description"), "ok": res["ok"],
                             "metrics": res["metrics"], "log_tail": (res.get("log_tail") or "")[-600:]})
            supp_file = self.write(f"rebuttal_results_v{v}_{r}.json", supp)
            self.call("enhancer", f"paper/{v}/enhance/{r}", cwd=pdir, add_dirs=dirs, paper_dir=pdir, best_ws=ws,
                      instructions="审稿意见：\n" + jdump(rev), supp_file=supp_file)
        notes = pdir / "revision_notes.md"
        reviews_file = self.write(f"meta_input_v{v}.json", {
            "reviews": reviews, "revision_notes": notes.read_text(encoding="utf-8") if notes.exists() else ""})
        meta = self.call("meta_reviewer", f"paper/{v}/meta", paper_dir=pdir, reviews_file=reviews_file)
        self.info[f"paper_v{v}"] = {"dir": str(pdir), "scores": [x.get("score") for x in reviews],
                                    "meta": meta.get("decision"), "best": best["id"]}
        self.state.save()
        self.state.log(f"元审稿：{meta.get('decision')}")
        return pdir, meta

    # ================= 审计（CoE Integrity Audit 的四项） =================
    def audit(self, pdir: Path) -> dict:
        self.state.set_stage("完整性审计")
        best = self.info["best"]
        ws = Path(best["ws"])
        report: dict = {}
        # I1 复现核验：从提交记录干净克隆一份，重新跑全集命令
        rws = self.ws(f"audit_repro_{slug(best['id'])}")
        clone_workspace(ws, rws)
        res = self.evaluate(rws, f"audit/repro/{slug(best['id'])}", "full")
        tol = float(self.cfg["eval"]["score_rel_tol"])
        rows, ok = [], bool(res["ok"])
        for k, v in (best["metrics"] or {}).items():
            got = (res["metrics"] or {}).get(k)
            rel = abs(got - v) / max(abs(v), 1e-12) if got is not None else None
            good = rel is not None and rel <= tol
            ok = ok and good
            rows.append({"metric": k, "recorded": v, "rerun": got, "rel_diff": rel, "ok": good})
        report["I1_复现核验"] = {"passed": ok, "rows": rows}
        # I2 规范核验：哈希 + 审计智能体看 diff
        viol = check_protected(ws, self.info["protected_hashes"])
        diff_file = self.write("diffs/audit.diff", diff_vs_baseline(ws))
        spec = self.call("spec_auditor", f"audit/spec/{slug(best['id'])}", diff_file=diff_file,
                         contract=jdump(self.contract))
        report["I2_规范核验"] = {"passed": not viol and not spec.get("violation"), "hash_violations": viol,
                               "issues": spec.get("issues", [])}
        # I3 参考文献核验：配置了 fetch_bibtex 脚本就用它，否则用内置的 Crossref / OpenReview / arXiv 核验
        bib = pdir / "references.bib"
        script = self.cfg["paths"].get("fetch_bibtex") or ""
        builtin = not available(script)
        if bib.exists() and self.cfg["audit"].get("verify_references", True) and \
                (not builtin or self.cfg["literature"].get("enabled", True)):
            def check():
                if builtin:
                    from .literature import verify_bib
                    return verify_bib(bib)
                return verify_references(bib, self.cfg["paths"]["python"], script)

            refs = self.state.step(f"audit/refs/{pdir.name}/0", check)
            bad = [r for r in refs if r["status"] in ("not_found", "mismatch")]
            if bad:
                self.call("enhancer", f"audit/fixrefs/{pdir.name}", cwd=pdir, add_dirs=[ws, self.art], paper_dir=pdir,
                          best_ws=ws, supp_file="（无）",
                          instructions="以下参考文献核验失败（查不到或标题不符），逐条重新核实；确实查不到的删除条目并"
                                       "改写引用它的句子，标题不符的换成正确条目：\n" + jdump(bad))
                refs = self.state.step(f"audit/refs/{pdir.name}/1", check)
            bad = [r for r in refs if r["status"] in ("not_found", "mismatch")]
            report["I3_参考文献核验"] = {"passed": not bad, "total": len(refs), "unverified": bad,
                                    "network_errors": [r for r in refs if r["status"] == "error"],
                                    "checker": "内置（Crossref / OpenReview / arXiv）" if builtin else script}
        else:
            report["I3_参考文献核验"] = {"passed": None, "note": "没有 references.bib，或核验已关闭"}
        # I4 方法-代码一致性
        al = self.call("alignment_auditor", f"audit/align/{pdir.name}", paper_dir=pdir, best_ws=ws, diff_file=diff_file)
        if not al.get("aligned"):
            self.call("enhancer", f"audit/fixalign/{pdir.name}", cwd=pdir, add_dirs=[ws, self.art], paper_dir=pdir,
                      best_ws=ws, supp_file="（无）",
                      instructions="方法描述与代码不一致，按代码实际做法修改论文（不改代码）：\n" + jdump(al.get("discrepancies")))
        report["I4_方法代码一致"] = {"passed_after_fix": True if not al.get("aligned") else None,
                                 "aligned_initially": al.get("aligned"), "discrepancies": al.get("discrepancies", [])}
        self.write("audit_report.json", report)
        self.info["audit"] = {k: v.get("passed", v.get("aligned_initially")) for k, v in report.items()}
        self.state.save()
        return report

    # ================= 导出 =================
    def export(self, pdir: Path | None) -> Path:
        final = self.run_dir / "final"
        final.mkdir(exist_ok=True)
        if pdir and Path(pdir).exists():
            shutil.copytree(pdir, final / "paper", dirs_exist_ok=True)
        best = self.info.get("best")
        if best:
            shutil.copytree(best["ws"], final / "code", dirs_exist_ok=True,
                            ignore=shutil.ignore_patterns(".git", "autosci_logs", "autosci_remote", "__pycache__"))
        rep = final / "reports"
        rep.mkdir(exist_ok=True)
        for name in ("limitations.json", "diagnosis.md", "traces.json", "audit_report.json", "baseline_metrics.json"):
            if (self.art / name).exists():
                shutil.copy(self.art / name, rep / name)
        if self.info.get("ablation_file") and Path(self.info["ablation_file"]).exists():
            shutil.copy(self.info["ablation_file"], rep / "ablation.json")
        (final / "summary.md").write_text(self.summary_md(), encoding="utf-8")
        return final

    def summary_md(self) -> str:
        res = self.state.data.get("result", {})
        lines = [f"# 全自动科研结果：{self.cfg['task']['name']}", "",
                 f"- 状态：{res.get('status', '进行中')}" + (f"（{res.get('reason')}）" if res.get("reason") else ""),
                 f"- 总花费：{self.state.spent_usd():.2f} 美元，{self.state.spent_tokens() / 1e6:.2f}M 等效 token", ""]
        best = self.info.get("best")
        if best:
            rec = self.ideas[best["id"]]
            lines += [f"## 最佳想法 {best['id']}：{rec['idea']['title']}", "", rec["idea"]["claim"], "",
                      "## 主结果（全集）", "", self.metrics_table(self.info["baseline"]["full"], best["metrics"]), ""]
        lines += ["## 全部想法", "", "| id | 来源 | 新颖性 | 状态 | 子集主指标 | 全集主指标 | 标题 |", "|---|---|---|---|---|---|---|"]
        for rec in self.ideas.values():
            lines.append(f"| {rec['id']} | {rec['origin']} | {(rec.get('novelty') or {}).get('novelty_score', '')} | "
                         f"{rec['status']} | {fmt(self.primary(rec.get('subset')))} | {fmt(self.primary(rec.get('full')))} | "
                         f"{rec['idea']['title']} |")
        for k, v in self.info.items():
            if k.startswith("paper_v"):
                lines.append(f"\n- {k}：审稿分数 {v['scores']}，元审稿 {v['meta']}")
        if self.info.get("audit"):
            lines += ["", "## 完整性审计", ""] + [f"- {k}：{v}" for k, v in self.info["audit"].items()]
        lines += ["", "## 各智能体花费", "", "| 智能体 | 调用次数 | 美元 | 等效 token | 秒 |", "|---|---|---|---|---|"]
        for a, s in sorted(self.state.cost_by_agent().items(), key=lambda x: -x[1]["tokens"]):
            lines.append(f"| {a} | {s['calls']} | {s['cost_usd']:.2f} | {s['tokens']:.0f} | {s['seconds']:.0f} |")
        return "\n".join(lines) + "\n"

    # ================= 总流程 =================
    def check_rainy_models(self) -> None:
        if self.cfg["backend"]["kind"] != "rainy":
            return
        try:
            info = self.backend.models()
        except Exception as e:    # noqa: BLE001
            raise AgentFailed(f"取 Rainy 的模型列表失败：{e}") from e
        try:
            for line in use_rainy_default(self.cfg, info):
                self.state.log(line)
        except ValueError as e:
            raise AgentFailed(str(e)) from e

    def run(self) -> dict:
        pdir = None
        try:
            self.check_rainy_models()
            self.prepare()
            self.reproduce_baseline()
            self.diagnose()
            self.find_limitations()
            self.generate_seed_ideas()
            self.explore_ideas()
            self.ablation_stage("a")
            for m in range(int(self.L["meta_refine"]) + 1):
                if m > 0:
                    self.ablation_stage(f"m{m}_")
                pdir, meta = self.write_and_review(m)
                if meta.get("decision") == "accept" or m == int(self.L["meta_refine"]):
                    break
                if not self.refine_best(meta.get("critique", ""), "元审稿驱动的方法改进", f"meta{m}"):
                    break
            self.info["final_paper"] = str(pdir)
            self.audit(pdir)
            self.state.data["result"] = {"status": "done"}
        except Stop as e:
            self.state.data["result"] = {"status": "stopped", "reason": str(e)}
        except BudgetExceeded as e:
            self.state.data["result"] = {"status": "paused_budget", "reason": str(e)}
        except AgentFailed as e:
            self.state.data["result"] = {"status": "paused_error", "reason": str(e)}
        except Paused as e:
            self.state.data["result"] = {"status": "paused_user", "reason": str(e)}
        self.state.save()
        self.state.event("result", **self.state.data["result"])
        final = self.export(pdir)
        self.state.log(f"结束：{self.state.data['result']}；结果在 {final}")
        return self.state.data["result"]
