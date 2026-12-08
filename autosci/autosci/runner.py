"""实验执行：编排程序自己跑评测命令、自己读指标文件，不采信智能体口头报告的数字。

- LocalRunner：在本机工作区里跑（Windows 上只用 Git 自带的 bash，绝不调用 System32\\bash.exe，那会拉起 WSL）。
- ServerHubRunner：用 serverhub 把工作区上传到服务器、后台跑、轮询、取回指标文件。
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import time
from dataclasses import dataclass
from pathlib import Path


@dataclass
class RunResult:
    ok: bool
    metrics: dict | None
    exit_code: int | None
    log_tail: str
    seconds: float
    where: str

    def brief(self) -> dict:
        return {"ok": self.ok, "metrics": self.metrics, "exit_code": self.exit_code,
                "log_tail": self.log_tail[-3000:], "seconds": round(self.seconds, 1), "where": self.where}


def flatten_metrics(obj, prefix: str = "") -> dict:
    """{"cifar": {"auroc": 0.9}} -> {"cifar/auroc": 0.9}；只保留数值。"""
    out: dict = {}
    if isinstance(obj, dict):
        for k, v in obj.items():
            out.update(flatten_metrics(v, f"{prefix}/{k}" if prefix else str(k)))
    elif isinstance(obj, (int, float)) and not isinstance(obj, bool):
        out[prefix or "value"] = float(obj)
    return out


def load_metrics(path: Path) -> dict | None:
    if not path.exists():
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (json.JSONDecodeError, UnicodeDecodeError):
        return None
    flat = flatten_metrics(data)
    return flat or None


def find_git_bash() -> str | None:
    if os.name != "nt":
        return shutil.which("bash")
    git = shutil.which("git")
    candidates = []
    if git:
        for parent in Path(git).resolve().parents:
            candidates += [parent / "bin" / "bash.exe", parent / "usr" / "bin" / "bash.exe"]
    candidates += [Path("C:/Program Files/Git/bin/bash.exe")]
    for c in candidates:
        if c.exists() and "system32" not in str(c).lower():
            return str(c)
    return None


class LocalRunner:
    def __init__(self, cfg: dict, run_name: str):
        self.bash = find_git_bash()
        self.prefix = (cfg["compute"].get("env_prefix") or "").strip()

    def run(self, ws: Path, cmd: str, metrics_file: str, timeout: int, label: str) -> RunResult:
        ws = Path(ws)
        if self.prefix:
            cmd = f"{self.prefix} {cmd}"
        logs = ws / "autosci_logs"
        logs.mkdir(exist_ok=True)
        mf = ws / metrics_file
        if mf.exists():
            mf.unlink()          # 防止读到旧结果
        log = logs / f"{label}.log"
        env = dict(os.environ, PYTHONUTF8="1", PYTHONIOENCODING="utf-8")
        t0 = time.time()
        code = None
        with open(log, "w", encoding="utf-8", errors="replace") as f:
            try:
                if self.bash:
                    proc = subprocess.run([self.bash, "-c", cmd], cwd=ws, stdout=f, stderr=subprocess.STDOUT,
                                          timeout=timeout, env=env)
                else:
                    proc = subprocess.run(cmd, shell=True, cwd=ws, stdout=f, stderr=subprocess.STDOUT,
                                          timeout=timeout, env=env)
                code = proc.returncode
            except subprocess.TimeoutExpired:
                f.write(f"\n[autosci] 超时（{timeout} 秒），已终止\n")
        tail = log.read_text(encoding="utf-8", errors="replace")[-4000:]
        metrics = load_metrics(mf)
        return RunResult(code == 0 and metrics is not None, metrics, code, tail, time.time() - t0, "local")


class ServerHubRunner:
    def __init__(self, cfg: dict, run_name: str):
        c = cfg["compute"]
        if not c.get("server"):
            raise ValueError("compute.runner = serverhub 时必须填 compute.server")
        self.sh = c["serverhub"]
        self.server = c["server"]
        self.gpus = c.get("gpus") or "auto"
        self.poll = int(c.get("poll_seconds") or 30)
        self.remote_parent = f"{c['remote_root'].rstrip('/')}/{run_name}"

    def _sh(self, *args, timeout: int = 600) -> str:
        env = dict(os.environ, PYTHONUTF8="1", MSYS_NO_PATHCONV="1")
        p = subprocess.run([self.sh, *args], capture_output=True, text=True, encoding="utf-8",
                           errors="replace", timeout=timeout, env=env)
        if p.returncode != 0:
            raise RuntimeError(f"serverhub {' '.join(args[:2])} 失败：{(p.stderr or p.stdout)[-800:]}")
        return p.stdout

    @staticmethod
    def _json(text: str):
        i = min([x for x in (text.find("{"), text.find("[")) if x >= 0], default=-1)
        return json.loads(text[i:]) if i >= 0 else None

    def remote_dir(self, ws: Path) -> str:
        return f"{self.remote_parent}/{Path(ws).name}"

    def run(self, ws: Path, cmd: str, metrics_file: str, timeout: int, label: str) -> RunResult:
        ws = Path(ws)
        t0 = time.time()
        self._sh("push", self.server, str(ws), self.remote_parent, timeout=1800)
        rdir = self.remote_dir(ws)
        wrapped = f"rm -f {metrics_file}; mkdir -p autosci_logs; {cmd}"
        job = self._json(self._sh("job", "start", self.server, wrapped, "--cwd", rdir,
                                  "--gpus", self.gpus, "--label", f"autosci-{label}"))
        job_id = job["id"]
        state, code, last = "running", None, ""
        while True:
            time.sleep(self.poll)
            try:
                jobs = self._json(self._sh("job", "ls", self.server, "--json", "--limit", "100")) or []
            except RuntimeError:
                continue              # 网络抖动：下次再查
            mine = next((j for j in jobs if j.get("id") == job_id), None)
            if mine:
                state, code, last = mine.get("state"), mine.get("exit_code"), mine.get("last_line") or ""
            if state not in ("running", "starting", "queued", "pending"):
                break
            if time.time() - t0 > timeout:
                self._sh("job", "kill", self.server, job_id)
                state = "timeout"
                break
        try:
            tail = self._sh("job", "logs", self.server, job_id, "--tail", "80")
        except RuntimeError:
            tail = last
        local_dir = ws / "autosci_remote" / label
        if local_dir.exists():
            shutil.rmtree(local_dir)
        local_dir.mkdir(parents=True)
        metrics = None
        try:
            self._sh("pull", self.server, f"{rdir}/{metrics_file}", str(local_dir))
            pulled = local_dir / Path(metrics_file).name
            metrics = load_metrics(pulled)
            if pulled.exists():
                dst = ws / metrics_file
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(pulled, dst)
        except RuntimeError as e:
            tail += f"\n[autosci] 取回指标文件失败：{e}"
        return RunResult(state == "done" and code == 0 and metrics is not None, metrics, code,
                         f"[任务 {job_id} 状态 {state}]\n{tail}", time.time() - t0, f"{self.server}:{rdir}")


def make_runner(cfg: dict, run_name: str):
    kind = cfg["compute"]["runner"]
    if kind == "local":
        return LocalRunner(cfg, run_name)
    if kind == "serverhub":
        return ServerHubRunner(cfg, run_name)
    raise ValueError(f"未知 runner：{kind}")
