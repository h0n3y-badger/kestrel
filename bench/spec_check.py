#!/usr/bin/env python3
"""Greedy output of the code-rewrite task, for checking that speculative decoding
leaves the text unchanged. Prints wall time, eval_count and a hash; --save writes
the text so two server configs can be diffed.

  spec_check.py MODEL [--think false] [--save FILE]
"""
import argparse
import hashlib
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from olbench import post, filler  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("model")
    ap.add_argument("--host", default="http://127.0.0.1:11435")
    ap.add_argument("--think", default="false")
    ap.add_argument("--n", type=int, default=512)
    ap.add_argument("--save")
    a = ap.parse_args()
    think = {"true": True, "false": False}.get(a.think, a.think)
    ask = "Rewrite the code above in full, unchanged except that every `self` parameter is renamed to `this`. Output only the code."
    body = {"model": a.model, "stream": False, "think": think, "keep_alive": "30m",
            "messages": [{"role": "user", "content": "fixed-prefix\n" + filler(6000) + "\n" + ask}],
            "options": {"temperature": 0, "seed": 1, "num_predict": a.n}}
    post(a.host, "/api/chat", {**body, "options": {**body["options"], "num_predict": 1}})
    t0 = time.perf_counter()
    r = post(a.host, "/api/chat", body)
    wall = time.perf_counter() - t0
    text = r["message"]["content"]
    print(f"{a.model}: wall {wall:.2f} s  eval_count {r['eval_count']}  "
          f"tg {(r['eval_count'] - 1) / (r['eval_duration'] / 1e9):.0f} tok/s  sha {hashlib.sha256(text.encode()).hexdigest()[:12]}")
    if a.save:
        with open(a.save, "w") as f:
            f.write(text)


if __name__ == "__main__":
    main()
