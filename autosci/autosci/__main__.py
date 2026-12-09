"""命令行入口。

  python -m autosci init   <任务目录>                       生成 task.toml、problem.md 模板
  python -m autosci run    <任务目录> [--run 名字] [--model M] [...]
                                                           运行；中断后重跑同一命令从断点继续
  python -m autosci status <运行目录>                        查看进度、想法表和花费
  python -m autosci pause  <运行目录>                        请求暂停（在下一次智能体调用前停下）
  python -m autosci doctor [--backend claude|rainy] [--task 任务目录]
                                                           检查外部工具和后端；rainy 后端还核对任务里的模型名
"""
from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

from . import __version__
from .config import (TASK_TEMPLATE, available, base_config, deep_merge, load_config, model_for, model_overrides,
                     use_rainy_default, user_config_path)


def cmd_init(args) -> int:
    d = Path(args.task_dir)
    d.mkdir(parents=True, exist_ok=True)
    toml = d / "task.toml"
    if toml.exists():
        print(f"{toml} 已存在，不覆盖")
    else:
        toml.write_text(TASK_TEMPLATE.format(name=d.name), encoding="utf-8")
    prob = d / "problem.md"
    if not prob.exists():
        prob.write_text("# 科学问题\n\n（想解决什么问题；现有最好的方法是哪篇、代码在 baseline/；"
                        "在哪些数据集和指标上比较；有什么已知的不足。）\n", encoding="utf-8")
    (d / "baseline").mkdir(exist_ok=True)
    print(f"已生成任务模板：{d}\n下一步：把现有最好方法的代码放进 {d / 'baseline'}，填写 problem.md 和 task.toml，然后\n"
          f"  python -m autosci run {d}")
    return 0


def _overrides(args) -> dict:
    o: dict = model_overrides(args.model)
    if args.backend:
        o.setdefault("backend", {})["kind"] = args.backend
    if args.budget_usd is not None:
        o.setdefault("budget", {})["total_usd"] = args.budget_usd
    if args.budget_tokens is not None:
        o.setdefault("budget", {})["total_tokens"] = args.budget_tokens
    if args.runner:
        o.setdefault("compute", {})["runner"] = args.runner
    if args.server:
        o.setdefault("compute", {})["server"] = args.server
    return o


def cmd_run(args) -> int:
    from .pipeline import Pipeline
    cfg = load_config(args.task_dir, _overrides(args))
    run_dir = Path(args.task_dir).resolve() / "runs" / (args.run or "main")
    print(f"autosci {__version__}｜任务 {cfg['task']['name']}｜后端 {cfg['backend']['kind']}｜"
          + (f"模型 {args.model}｜" if args.model else "") + f"执行 {cfg['compute']['runner']}｜预算 {cfg['budget']['total_usd']} 美元｜运行目录 {run_dir}")
    ctl = run_dir / "control.json"
    if ctl.exists():
        try:
            if json.loads(ctl.read_text(encoding="utf-8") or "{}").get("pause"):
                ctl.write_text(json.dumps({"pause": False}), encoding="utf-8")
                print("已清除上次的暂停请求，继续运行")
        except json.JSONDecodeError:
            pass
    result = Pipeline(cfg, run_dir).run()
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result.get("status") == "done" else 2


def cmd_status(args) -> int:
    run_dir = Path(args.run_dir)
    sp = run_dir / "state.json"
    if not sp.exists():
        print(f"{run_dir} 下没有 state.json")
        return 1
    from .state import RunState
    st = RunState.__new__(RunState)
    st.dir, st.path, st.ledger_path = run_dir, sp, run_dir / "ledger.jsonl"
    st.data = json.loads(sp.read_text(encoding="utf-8"))
    print(f"阶段：{st.data.get('stage')}｜结果：{st.data.get('result', '进行中')}")
    print(f"花费：{st.spent_usd():.2f} 美元，{st.spent_tokens() / 1e6:.2f}M 等效 token")
    info = st.data["info"]
    if info.get("best"):
        print(f"当前最佳想法：{info['best']['id']}")
    print("\n想法：")
    for rec in st.data["ideas"].values():
        nov = (rec.get("novelty") or {}).get("novelty_score", "")
        print(f"  {rec['id']:<14} {rec['origin']:<8} 新颖性 {str(nov):<4} {rec['status']:<10} {rec['idea']['title']}")
    print("\n各智能体花费：")
    for a, s in sorted(st.cost_by_agent().items(), key=lambda x: -x[1]["tokens"]):
        print(f"  {a:<22} {s['calls']:>3} 次  {s['cost_usd']:>8.2f} 美元  {s['tokens'] / 1e6:>7.2f}M token")
    return 0


def cmd_pause(args) -> int:
    p = Path(args.run_dir) / "control.json"
    p.write_text(json.dumps({"pause": True}), encoding="utf-8")
    print(f"已写入 {p}；编排程序会在下一次智能体调用或评测前停下。继续运行：重跑同一条 run 命令。")
    return 0


def rainy_model_report(info: dict, cfg: dict, task: bool) -> tuple:
    """op=models 的结果对照任务配置：模型在不在、有没有密钥、价格是否已知、推理档位是否支持、查新能不能联网。
    没给任务时只列出 Rainy 里的模型。返回 (能否运行, 要打印的行)。"""
    from .agents import AGENTS
    known = {str(m["model"]): m for m in info.get("models") or [] if isinstance(m, dict) and m.get("model")}
    lines = [f"Rainy 里配好的模型 {len(known)} 个；联网工具（要有存了密钥的 DeepSeek 模型）："
             f"{'可用' if info.get('webSearch') else '不可用'}"]
    if not task:
        for name, m in known.items():
            tags = [t for t, on in (("默认", m.get("default")), ("本地", m.get("local")),
                                    ("没有存密钥", m.get("hasKey") is False),
                                    ("价格未知", m.get("priceKnown") is False)) if on]
            levels = m.get("reasoning") or []
            tags.append("推理档位 " + "/".join(levels) if levels else "不支持推理档位")
            lines.append(f"  {name}：{'，'.join(tags)}")
        return True, lines
    efforts: dict = {}          # 模型 → 会用哪些推理档位调用它
    web_needed = False
    for agent, spec in AGENTS.items():
        name = model_for(cfg, agent, spec["role"])
        effort = cfg["effort"].get(spec["role"]) or ""
        efforts.setdefault(name, set()).update([effort] if effort else [])
        web_needed = web_needed or bool(spec.get("web"))
    ok = True
    for name in sorted(efforts):
        m = known.get(name)
        if m is None:
            lines.append(f"  {name}：Rainy 里没有这个模型，改 [models] 或在 Rainy 里添加")
            ok = False
            continue
        notes = []
        if m.get("hasKey") is False:
            notes.append("没有存密钥")
            ok = False
        if m.get("priceKnown") is False:
            notes.append("价格未知，花费按 token 计，请设 budget.total_tokens")
        levels = m.get("reasoning") or []
        for e in sorted(efforts[name]):
            if not levels and e != "off":
                notes.append(f"不支持推理档位，effort = {e} 不起作用")
            elif levels and e not in levels and e != "off":
                notes.append(f"没有 {e} 档，Rainy 会换成最接近的档位")
        lines.append(f"  {name}：{'；'.join(notes) or '可用'}")
    if web_needed and not info.get("webSearch"):
        lines.append("  查新智能体拿不到联网工具（Rainy 里没有存了密钥的 DeepSeek 模型）；编排程序自己的文献检索不受影响")
    return ok, lines


def cmd_doctor(args) -> int:
    from .llm import AgentCall, make_backend
    from .runner import find_git_bash
    over = deep_merge({"backend": {"kind": args.backend}}, model_overrides(args.model))
    cfg = load_config(args.task, over) if args.task else deep_merge(base_config(), over)
    print(f"Python {sys.version.split()[0]}；Git Bash：{find_git_bash() or '没找到（会用 cmd）'}")
    uc = user_config_path()
    print(f"用户级配置：{uc}（{'已读取' if uc.exists() else '不存在，用默认值'}）")
    labels = {"skills_dir": ("科研方法文档", "未配置，提示词不引用"),
              "search_papers": ("查新检索", "用内置的 OpenAlex + arXiv 检索"),
              "fetch_bibtex": ("参考文献核验", "用内置的 Crossref / OpenReview / arXiv 核验"),
              "paper_fetch": ("论文全文下载", "用内置下载，只支持 arXiv")}
    for k, (label, fallback) in labels.items():
        v = cfg["paths"].get(k) or ""
        print(f"  {label}：{v if available(v) else fallback}")
    print(f"  OpenAlex 密钥（环境变量 OPENALEX_API_KEY）：{'已设置' if os.environ.get('OPENALEX_API_KEY') else '未设置，用按出口 IP 共享的免费额度，可能用完'}")
    backend = make_backend(cfg)
    role = "code" if args.code else "text"
    if args.backend == "rainy":
        print(f"Rainy：{backend.exe or '没找到（填 backend.rainy_cmd 或设 RAINY_AGENT_EXE）'}")
        if not backend.exe:
            return 1
        try:
            info = backend.models()
        except Exception as e:    # noqa: BLE001
            print(f"列出 Rainy 模型失败：{e}")
            return 1
        try:
            fallback = use_rainy_default(cfg, info)      # 和 run 用同样的规则
        except ValueError as e:
            print(e)
            return 1
        ok, lines = rainy_model_report(info, cfg, bool(args.task))
        print("\n".join(lines[:1] + fallback + lines[1:]))
        if not ok:
            return 1
    model = model_for(cfg, "doctor", role)
    schema = {"type": "object", "properties": {"ok": {"type": "boolean"}, "echo": {"type": "string"}},
              "required": ["ok", "echo"]}
    import tempfile
    tmp = Path(tempfile.mkdtemp(prefix="autosci_doctor_"))
    if args.code:
        prompt = ("Create a file hello.py in the current directory that prints 'autosci-ok', run it with python, "
                  "then return ok=true and echo set to exactly what it printed.")
        mode = "code"
    else:
        prompt, mode = "Return ok=true and echo='autosci'.", "text"
    call = AgentCall(name="doctor", prompt=prompt, mode=mode, role=role, model=model, cwd=tmp, schema=schema,
                     max_usd=0.5, timeout=300, effort=cfg["effort"].get(role, ""))
    print(f"试调用：{mode} 模式，模型 {model}" + (f"，推理档位 {call.effort}" if call.effort else ""))
    res = backend.run(call)
    if args.code:
        made = (tmp / "hello.py").exists()
        print(f"code 模式：hello.py {'已创建' if made else '没有创建'}" + ("" if made else f"（临时目录保留在 {tmp}）"))
        res.is_error = res.is_error or not made
    for w in res.warnings:
        print(f"后端提醒：{w}")
    print(f"后端 {args.backend}：{'正常' if not res.is_error else '失败'}；输出 {res.output}；"
          f"花费 {res.cost_usd}；token {res.usage}；{res.steps} 轮；耗时 {res.seconds:.1f} 秒")
    if not res.is_error:
        import shutil
        shutil.rmtree(tmp, ignore_errors=True)
    else:
        print("错误信息：", res.text[:800])
        if "Not logged in" in res.text:
            print("提示：在 Claude 桌面应用的会话里启动时，子进程拿不到你终端里的登录或中转配置；请在普通 PowerShell 窗口里运行。")
    return 0 if not res.is_error else 1


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(prog="autosci", description="全自动科研系统")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("init")
    p.add_argument("task_dir")
    p.set_defaults(fn=cmd_init)
    p = sub.add_parser("run")
    p.add_argument("task_dir")
    p.add_argument("--run", help="运行名（默认 main），同名即续跑")
    p.add_argument("--backend", choices=["claude", "rainy", "mock"])
    p.add_argument("--model", help="三个角色（text / review / code）都用这个模型，agent_models 的单独指定仍然生效；"
                                   "rainy 后端写 provider/model")
    p.add_argument("--budget-usd", type=float)
    p.add_argument("--budget-tokens", type=float)
    p.add_argument("--runner", choices=["local", "serverhub"])
    p.add_argument("--server")
    p.set_defaults(fn=cmd_run)
    p = sub.add_parser("status")
    p.add_argument("run_dir")
    p.set_defaults(fn=cmd_status)
    p = sub.add_parser("pause")
    p.add_argument("run_dir")
    p.set_defaults(fn=cmd_pause)
    p = sub.add_parser("doctor")
    p.add_argument("--backend", default="claude", choices=["claude", "rainy", "mock"])
    p.add_argument("--model", help="同 run 的 --model")
    p.add_argument("--task", help="任务目录：按该任务的配置检查（rainy 后端会核对模型名）")
    p.add_argument("--code", action="store_true", help="同时测试 code 模式（在临时目录写文件并运行）")
    p.set_defaults(fn=cmd_doctor)
    args = ap.parse_args(argv)
    return args.fn(args)


if __name__ == "__main__":
    sys.exit(main())
