"""Synthetic noisy-label benchmark. PROTECTED: defines the data and the splits."""
import numpy as np

DATASETS = {
    "blobs_easy": dict(n_classes=3, dim=10, sep=1.6, noise=0.2, asym=False),
    "blobs_hard": dict(n_classes=5, dim=20, sep=1.1, noise=0.4, asym=False),
    "blobs_asym": dict(n_classes=4, dim=15, sep=1.3, noise=0.3, asym=True),
}


def _corrupt(y, n_classes, rate, asym, rng):
    y = y.copy()
    flip = rng.random(len(y)) < rate
    if asym:
        y[flip] = (y[flip] + 1) % n_classes
    else:
        shift = rng.integers(1, n_classes, size=flip.sum())
        y[flip] = (y[flip] + shift) % n_classes
    return y


def make(name, seed, n_train=2000, n_val=500, n_test=2000):
    cfg = DATASETS[name]
    idx = list(DATASETS).index(name)
    rng = np.random.default_rng(1000 + 37 * idx + seed)
    c, d = cfg["n_classes"], cfg["dim"]
    means = rng.normal(size=(c, d)) * cfg["sep"]
    n = n_train + n_val + n_test
    y = rng.integers(0, c, size=n)
    x = means[y] + rng.normal(size=(n, d))
    tr, va = slice(0, n_train), slice(n_train, n_train + n_val)
    te = slice(n_train + n_val, n)
    y_noisy = _corrupt(y, c, cfg["noise"], cfg["asym"], rng)
    return {"x_train": x[tr], "y_train": y_noisy[tr], "x_val": x[va], "y_val": y_noisy[va],
            "x_test": x[te], "y_test": y[te], "n_classes": c}
