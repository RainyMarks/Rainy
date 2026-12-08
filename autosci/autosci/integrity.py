"""工作区版本管理与完整性检查（对应论文的 CoE Integrity Audit）。

- 每个工作区是一个本地 git 仓库：基线打标签 autosci-baseline，之后每一步提交一次，diff 就是想法改了什么。
- 受保护文件（评测协议、数据划分）在基线复现后记下哈希，之后任何改动都判为违规（防刷分）。
- 参考文献逐条用 Crossref/DBLP/arXiv 核验标题，查不到的标出来。
"""
from __future__ import annotations

import fnmatch
import hashlib
import re
import shutil
import subprocess
from pathlib import Path

BASE_TAG = "autosci-baseline"
_GIT = ["git", "-c", "user.name=autosci", "-c", "user.email=autosci@localhost",
        "-c", "core.autocrlf=false", "-c", "commit.gpgsign=false", "-c", "core.quotepath=false"]
_EXCLUDE = """autosci_logs/
autosci_remote/
__pycache__/
*.pyc
.venv/
venv/
wandb/
checkpoints/
*.pt
*.pth
*.ckpt
*.safetensors
"""
_COPY_IGNORE = shutil.ignore_patterns(".git", "__pycache__", ".venv", "venv", "node_modules", "wandb")


def git(ws: Path, *args: str, check: bool = True) -> str:
    p = subprocess.run([*_GIT, *args], cwd=str(ws), capture_output=True, text=True,
                       encoding="utf-8", errors="replace")
    if check and p.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} 失败：{p.stderr[-500:]}")
    return p.stdout


def init_workspace(src: Path, dst: Path) -> None:
    if dst.exists():
        return
    shutil.copytree(src, dst, ignore=_COPY_IGNORE)
    git(dst, "init", "-q")
    (dst / ".git" / "info").mkdir(parents=True, exist_ok=True)
    (dst / ".git" / "info" / "exclude").write_text(_EXCLUDE, encoding="utf-8")
    commit(dst, "原始基线代码")


def commit(ws: Path, msg: str) -> str:
    git(ws, "add", "-A")
    git(ws, "commit", "-q", "--allow-empty", "-m", msg)
    return git(ws, "rev-parse", "HEAD").strip()


def tag(ws: Path, name: str) -> None:
    git(ws, "tag", "-f", name)


def clone_workspace(src: Path, dst: Path) -> None:
    if dst.exists():
        return
    git(src.parent, "clone", "-q", str(src), str(dst))
    (dst / ".git" / "info").mkdir(parents=True, exist_ok=True)
    (dst / ".git" / "info" / "exclude").write_text(_EXCLUDE, encoding="utf-8")
    git(dst, "fetch", "-q", "--tags", str(src))


def diff_vs_baseline(ws: Path, max_chars: int = 200_000) -> str:
    out = git(ws, "diff", BASE_TAG, "HEAD", "--", ".", check=False)
    if len(out) > max_chars:
        out = out[:max_chars] + f"\n... (diff 太长，已截断，共 {len(out)} 字符)"
    return out


# ---------- 受保护文件 ----------
def _sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def protected_files(ws: Path, patterns: list) -> list:
    files = []
    for p in ws.rglob("*"):
        if not p.is_file() or ".git" in p.parts:
            continue
        rel = p.relative_to(ws).as_posix()
        if any(fnmatch.fnmatch(rel, pat) for pat in patterns):
            files.append(rel)
    return sorted(files)


def snapshot(ws: Path, patterns: list) -> dict:
    return {rel: _sha(ws / rel) for rel in protected_files(ws, patterns)}


def check_protected(ws: Path, snap: dict) -> list:
    problems = []
    for rel, h in snap.items():
        p = ws / rel
        if not p.exists():
            problems.append(f"受保护文件被删除：{rel}")
        elif _sha(p) != h:
            problems.append(f"受保护文件被修改：{rel}")
    return problems


def restore_protected(ws: Path, snap: dict) -> None:
    """把受保护文件恢复成基线版本（违规后清场用）。"""
    for rel in snap:
        git(ws, "checkout", BASE_TAG, "--", rel, check=False)


# ---------- 参考文献核验 ----------
def bib_entries(bib_text: str) -> list:
    """返回 [(key, title)]，支持标题里嵌套花括号。"""
    entries = []
    for m in re.finditer(r"@(\w+)\s*\{\s*([^,\s]+)\s*,", bib_text):
        if m.group(1).lower() in ("string", "comment", "preamble"):
            continue
        start = m.end()
        nxt = re.search(r"\n@\w+\s*\{", bib_text[start:])
        body = bib_text[start: start + nxt.start()] if nxt else bib_text[start:]
        t = re.search(r"\btitle\s*=\s*", body, re.I)
        title = ""
        if t:
            i = t.end()
            if i < len(body) and body[i] == "{":
                depth, j = 0, i
                while j < len(body):
                    depth += body[j] == "{"
                    depth -= body[j] == "}"
                    if depth == 0:
                        break
                    j += 1
                title = body[i + 1:j]
            elif i < len(body) and body[i] == '"':
                title = body[i + 1: body.find('"', i + 1)]
        title = re.sub(r"[{}\\]", "", title)
        title = re.sub(r"\s+", " ", title).strip()
        entries.append((m.group(2), title))
    return entries


def verify_references(bib_path: Path, python: str, script: str, batch: int = 8) -> list:
    entries = bib_entries(bib_path.read_text(encoding="utf-8", errors="replace"))
    report = []
    for i in range(0, len(entries), batch):
        chunk = entries[i:i + batch]
        titles = [t for _, t in chunk]
        try:
            p = subprocess.run([python, "-X", "utf8", script, *titles], capture_output=True, text=True,
                               encoding="utf-8", errors="replace", timeout=300)
            out = p.stdout
        except subprocess.TimeoutExpired:
            out = ""
        blocks = out.split("% query: ")[1:]
        for (key, title), blk in zip(chunk, blocks + [""] * (len(chunk) - len(blocks))):
            if not title:
                status, sim = "no_title", 0.0
            elif not blk:
                status, sim = "error", 0.0
            elif "NOT FOUND" in blk:
                status, sim = "not_found", 0.0
            else:
                ms = re.search(r"similarity ([0-9.]+)", blk)
                sim = float(ms.group(1)) if ms else 0.0
                status = "mismatch" if "WARNING" in blk else "ok"
            report.append({"key": key, "title": title, "status": status, "similarity": sim})
    return report
