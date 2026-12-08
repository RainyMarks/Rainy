"""Run the benchmark. --subset: one dataset, one seed (quick screening). Default: all datasets, 3 seeds."""
import argparse

import data
import eval_protocol
import model


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--subset", action="store_true")
    ap.add_argument("--seeds", type=int, default=3)
    ap.add_argument("--out", default="results/metrics.json")
    args = ap.parse_args()
    names = ["blobs_hard"] if args.subset else list(data.DATASETS)
    seeds = [0] if args.subset else list(range(args.seeds))
    results = {}
    for name in names:
        accs = []
        for seed in seeds:
            d = data.make(name, seed)
            m = model.build(d["n_classes"], seed).fit(d["x_train"], d["y_train"], d["x_val"], d["y_val"])
            accs.append(eval_protocol.accuracy(m.predict(d["x_test"]), d["y_test"]))
        results[name] = accs
    out = eval_protocol.write_metrics(results, args.out)
    print({k: round(v["acc_mean"], 4) for k, v in out["datasets"].items()}, "mean_acc", round(out["mean_acc"], 4))


if __name__ == "__main__":
    main()
