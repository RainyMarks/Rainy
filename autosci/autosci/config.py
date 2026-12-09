"""配置，按顺序合并：包内通用默认值 → 用户级配置 → 任务目录的 task.toml → 命令行参数。

- 用户级配置放个人的路径（技能目录、serverhub、检索脚本），默认在 ~/.autosci/config.toml，
  可用环境变量 AUTOSCI_CONFIG 指定别的位置。包里不写任何个人路径。
- 默认的循环次数取自 ScientistTwo 论文附录 A.2（arXiv:2609.19644）。
"""
from __future__ import annotations

import copy
import os
import tomllib
from pathlib import Path

DEFAULTS: dict = {
    "task": {
        "name": "",
        "problem": "problem.md",      # 科学问题说明（必填）
        "paper": "",                  # SOTA 论文：.txt/.md 路径，或 arXiv 链接（用 paper_fetch 下载）
        "baseline": "baseline",       # 基线代码目录（必填）
        "venue": "ICLR 2025",
        "data_note": "",              # 数据放在哪、怎么获取（给编码智能体看）
    },
    # 评测约定。留空的项由“基线复现智能体”决定并写回 state.json。
    "eval": {
        "subset_cmd": "",
        "full_cmd": "",
        "metrics_file": "results/metrics.json",
        "primary_metric": "",
        "higher_is_better": True,
        "protected": [],              # 受保护文件（glob，相对工作区）：评测协议、数据划分等
        "score_rel_tol": 0.02,        # 复现核验允许的相对误差
        "timeout_subset": 2 * 3600,
        "timeout_full": 12 * 3600,
    },
    # 循环上限（论文附录 A.2）
    "loop": {
        "limitation_rounds": 16,      # 局限提取-核验最多轮数
        "n_seed": 8,                  # 种子想法数量（论文未给出，取 8）
        "n0": 2,                      # 第 0 轮评估的种子想法数
        "idea_rounds": 4,             # 想法实验最多轮数
        "success_target": 4,          # 拿到这么多个成功想法就提前停
        "eng_rounds": 2,              # 工程改进最多轮数（子集、全集各自）
        "ablation_refine": 1,         # 消融驱动的改进最多次数
        "review_rounds": 2,           # 模拟审稿-反驳最多轮数
        "accept_score": 8,            # 审稿分数达到即停（1-10，ICLR 标准）
        "meta_refine": 1,             # 元审稿驱动的改进最多次数
        "novelty_refs": 2,            # 每个想法检索几篇参考文献
    },
    # 在论文流程之上加的研究方法环节（失败诊断、机制干预、知识发现），可关掉以严格复现论文
    "research": {
        "empirical_diagnosis": True,  # 基线复现后先实测失败条件，再提取局限
        "mechanism_experiments": True,  # 消融阶段为解释性论断安排干预实验
        "knowledge_findings": True,   # 论文贡献要写知识层面的发现
    },
    # 模型：按角色分配，也可按智能体名单独指定
    "models": {
        "text": "sonnet",             # 局限、想法、规划类
        "review": "opus",             # 各类评审、比较、元审稿
        "code": "opus",               # 编码、实验、写论文
    },
    "agent_models": {},               # 例如 { reviewer = "opus", idea_generator = "opus" }
    # 推理强度，空 = 用后端默认。claude 后端：low/medium/high/xhigh/max；
    # rainy 后端另外接受 off/minimal，模型不支持的档位取最接近的
    "effort": {"text": "", "review": "", "code": ""},
    "budget": {
        "total_usd": 150.0,           # 整次运行的美元上限，超出即暂停（加大后重跑同一命令即可续上）；0 表示不限
        "total_tokens": 0,            # 等效 token 上限（输入+缓存写入+输出+0.1×缓存读取）；0 表示不限。
                                      # 中转或自定义模型拿不到美元价格时用它控制花费
        "per_call_usd": {"text": 3.0, "review": 5.0, "code": 40.0},
        "per_call_tokens": {"text": 0, "review": 0, "code": 0},
    },
    "timeouts": {"text": 1800, "review": 3600, "code": 6 * 3600},
    "backend": {
        "kind": "claude",             # claude | rainy | mock
        "claude_cmd": "claude",
        "rainy_cmd": "",              # 留空时用 Rainy 启动本程序时设的环境变量 RAINY_AGENT_EXE
        "setting_sources": "project,local",   # claude 后端：不加载用户级设置和钩子
        "extra_args": [],
        "retries": 2,
        "max_steps": {"text": 0, "review": 0, "code": 0},   # rainy 后端每次调用的步数上限；0 用 Rainy 默认（read 40，auto 200）
    },
    "compute": {
        "runner": "local",            # local | serverhub
        "env_prefix": "",             # 本机评测命令前加的前缀，用来进入实验环境，例如 "source .venv/Scripts/activate &&"
                                      # （编排程序用的 Python 和实验用的 Python 可以不是同一个）
        "server": "",                 # serverhub 的服务器名（servers.json 里配的名字）
        "gpus": "auto",
        "remote_root": "serverhub/autosci",   # 远端相对家目录的路径
        "serverhub": "serverhub",     # serverhub 命令行；不在 PATH 上时在用户级配置里写完整路径
        "poll_seconds": 30,
        "remote_note": "",            # 给编码智能体的补充说明（环境、数据位置）
    },
    "audit": {
        "verify_references": True,    # 逐条联网核验参考文献
    },
    # 查新检索：没配置 paths.search_papers 时用内置的 OpenAlex + arXiv 检索（autosci/literature.py）
    "literature": {
        "enabled": True,
        "limit": 5,                   # 每条检索式每个来源取几篇
        "since": 2021,                # OpenAlex 只取这一年以后的；0 = 不限
    },
    # 自定义外部工具，留空或路径不存在时用内置实现或跳过（见 README 的“文献工具”）
    "paths": {
        "skills_dir": "",             # 研究方法技能目录（含 research-ideation、experiments、paper-writing）
        "search_papers": "",          # 自定义文献检索脚本，查新用；没有时用内置检索
        "fetch_bibtex": "",           # BibTeX 获取与核验脚本；没有时跳过参考文献逐条核验
        "paper_fetch": "",            # 自定义论文全文下载脚本（输出 TEXT_FILE=<路径>）；没有时内置的只支持 arXiv
        "python": "python",           # 运行上面这些脚本用的解释器
    },
}


def user_config_path() -> Path:
    return Path(os.environ.get("AUTOSCI_CONFIG") or Path.home() / ".autosci" / "config.toml")


def base_config() -> dict:
    """包内默认值合并用户级配置。"""
    cfg = copy.deepcopy(DEFAULTS)
    p = user_config_path()
    if p.exists():
        with open(p, "rb") as f:
            cfg = deep_merge(cfg, tomllib.load(f))
    return cfg


def available(path: str) -> bool:
    return bool(path) and Path(path).exists()


def deep_merge(base: dict, over: dict) -> dict:
    out = copy.deepcopy(base)
    for k, v in over.items():
        if isinstance(v, dict) and isinstance(out.get(k), dict):
            out[k] = deep_merge(out[k], v)
        else:
            out[k] = v
    return out


def load_config(task_dir: str | Path, overrides: dict | None = None) -> dict:
    task_dir = Path(task_dir).resolve()
    toml_path = task_dir / "task.toml"
    if not toml_path.exists():
        raise FileNotFoundError(f"没有找到 {toml_path}，先用 `python -m autosci init {task_dir}` 生成模板")
    with open(toml_path, "rb") as f:
        user = tomllib.load(f)
    cfg = deep_merge(base_config(), user)
    if overrides:
        cfg = deep_merge(cfg, overrides)
    cfg["task"]["dir"] = str(task_dir)
    if not cfg["task"]["name"]:
        cfg["task"]["name"] = task_dir.name
    for key in ("problem", "baseline"):
        p = task_dir / cfg["task"][key]
        if not p.exists():
            raise FileNotFoundError(f"task.{key} 指向的 {p} 不存在")
    return cfg


def model_for(cfg: dict, agent_name: str, role: str) -> str:
    return cfg["agent_models"].get(agent_name) or cfg["models"][role]


def model_overrides(model: str | None) -> dict:
    """命令行的 --model：三个角色都用它，agent_models 的单独指定仍然生效。"""
    return {"models": {"text": model, "review": model, "code": model}} if model else {}


def use_rainy_default(cfg: dict, info: dict) -> list:
    """rainy 后端：模型名不是 provider/model 写法、Rainy 里也没有这个名字时（比如默认配置的 sonnet、opus），
    换成 Rainy 里设为默认的模型，什么都没配的任务也能跑。直接改 cfg 的 models 和 agent_models，返回说明行。
    要换却没有默认模型时抛 ValueError。info 是 op=models 的结果。"""
    models = [m for m in info.get("models") or [] if isinstance(m, dict) and m.get("model")]
    known = {str(m["model"]) for m in models}
    default = next((str(m["model"]) for m in models if m.get("default")), "")
    changed = []
    for table in ("models", "agent_models"):
        for k, name in list(cfg[table].items()):
            if "/" in str(name) or str(name) in known:
                continue
            if not default:
                raise ValueError(f"{table}.{k} = {name!r} 不是 Rainy 的 provider/model 写法，Rainy 里也没有设为默认的模型；"
                                 f"在任务配置的 [models] 里写 provider/model，或在 Rainy 里选一个模型")
            cfg[table][k] = default
            changed.append(f"{table}.{k} = {name!r}")
    if not changed:
        return []
    return [f"模型：{'、'.join(changed)} 不是 Rainy 的 provider/model 写法，改用 Rainy 里设为默认的模型 {default}"]


TASK_TEMPLATE = '''# 全自动科研任务配置。没写的项用默认值（见 autosci/config.py）。

[task]
name = "{name}"
problem = "problem.md"        # 科学问题：想解决什么、现有最好方法是谁、在哪些基准和指标上比
paper = ""                    # 现有最好方法的论文：本地 .txt/.md，或 arXiv 链接（自动下载）
baseline = "baseline"         # 现有最好方法的代码（会被复制，原目录不改）
venue = "ICLR 2025"
data_note = ""                # 数据在哪、怎么获取

[eval]
# 下面四项可留空，由基线复现智能体决定；写了就按你写的来
subset_cmd = ""               # 在子集上跑一遍并写出指标文件的命令
full_cmd = ""                 # 在全部基准上跑（建议多种子，指标文件里写均值和标准差）
metrics_file = "results/metrics.json"
primary_metric = ""
higher_is_better = true
protected = []                # 不许智能体改的文件，例如 ["eval.py", "data/splits/*"]

[budget]
total_usd = 150.0             # 整次运行的花费上限，到了就暂停；加大后重跑同一命令即可续上

[compute]
runner = "local"              # local：本机跑；serverhub：放到服务器上跑
server = ""                   # runner=serverhub 时填服务器名（serverhub 的 servers.json 里配的名字）
'''
