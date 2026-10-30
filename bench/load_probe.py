#!/usr/bin/env python3
"""Model load latency on the bench server, split into two cases:

  load:   nothing resident (llama-server process gone) -> time an empty /api/generate
  switch: model X resident -> time an empty /api/generate for model Y

  load_probe.py MODEL_X MODEL_Y [--n 5]

Models should be warm in the page cache (run once before measuring) so disk
reads don't swamp scheduler/runner overhead.
"""
import argparse
import statistics
import subprocess
import sys
import os
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from olbench import post  # noqa: E402


def runner_pids():
    out = subprocess.run(["pgrep", "-u", str(os.getuid()), "-f", "/usr/lib/ollama/llama-server"],
                         capture_output=True, text=True).stdout
    return out.split()


def unload_all(host, models):
    for m in models:
        post(host, "/api/generate", {"model": m, "keep_alive": 0})
    while runner_pids():
        time.sleep(0.05)
    time.sleep(1.0)


def timed_load(host, model):
    t0 = time.perf_counter()
    post(host, "/api/generate", {"model": model, "keep_alive": "30m"})
    return time.perf_counter() - t0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("x")
    ap.add_argument("y")
    ap.add_argument("--host", default="http://127.0.0.1:11435")
    ap.add_argument("--n", type=int, default=5)
    a = ap.parse_args()
    both = [a.x, a.y]

    for m in both:  # warm page cache
        unload_all(a.host, both)
        timed_load(a.host, m)
    res = {f"load {a.x}": [], f"load {a.y}": [], f"switch ->{a.y}": [], f"switch ->{a.x}": []}
    for _ in range(a.n):
        unload_all(a.host, both)
        res[f"load {a.x}"].append(timed_load(a.host, a.x))
        res[f"switch ->{a.y}"].append(timed_load(a.host, a.y))
        unload_all(a.host, both)
        res[f"load {a.y}"].append(timed_load(a.host, a.y))
        res[f"switch ->{a.x}"].append(timed_load(a.host, a.x))
    for k, v in res.items():
        print(f"{k:<28} median {statistics.median(v):6.2f} s   min {min(v):6.2f}   max {max(v):6.2f}")


if __name__ == "__main__":
    main()
