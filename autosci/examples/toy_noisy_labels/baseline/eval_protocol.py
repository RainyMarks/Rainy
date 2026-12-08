"""Evaluation protocol. PROTECTED: metric definition and output format."""
import json
import os

import numpy as np


def accuracy(pred, y):
    return float(np.mean(np.asarray(pred) == np.asarray(y)))


def write_metrics(per_dataset, path):
    """per_dataset: {name: [acc for each seed]}"""
    out = {"datasets": {}}
    for name, accs in per_dataset.items():
        out["datasets"][name] = {"acc_mean": float(np.mean(accs)), "acc_std": float(np.std(accs)), "n_seeds": len(accs)}
    out["mean_acc"] = float(np.mean([v["acc_mean"] for v in out["datasets"].values()]))
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(out, f, indent=2)
    return out
