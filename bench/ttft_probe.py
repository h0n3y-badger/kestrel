#!/usr/bin/env python3
"""TTFT A/B on a loaded model: alternate two request variants many times.

  ttft_probe.py MODEL --a '{"truncate": true}' --b '{"truncate": false}' [--n 15]

Each variant is a JSON object of top-level /api/chat fields merged into the
request. Prompts get a fresh nonce so nothing is served from the prompt cache.
"""
import argparse
import json
import statistics
import sys
import os

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import olbench  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("model")
    ap.add_argument("--host", default="http://127.0.0.1:11435")
    ap.add_argument("--a", default='{"truncate": true}')
    ap.add_argument("--b", default='{"truncate": false}')
    ap.add_argument("--n", type=int, default=15)
    ap.add_argument("--think", default="false")
    a = ap.parse_args()
    think = {"true": True, "false": False}.get(a.think, a.think)
    variants = {"A": json.loads(a.a), "B": json.loads(a.b)}

    prompts = {"short": lambda: olbench.nonce() + " Say hi.",
               "medium": lambda: olbench.nonce() + "\n" + olbench.filler(2500) + "\nWhat is this?"}
    olbench.chat_stream(a.host, a.model, [{"role": "user", "content": "hi"}], {"num_predict": 4}, think)
    for pname, mk in prompts.items():
        res = {"A": [], "B": []}
        for _ in range(a.n):
            for v in ("A", "B"):
                olbench.EXTRA.clear()
                olbench.EXTRA.update(variants[v])
                t, _, fin = olbench.chat_stream(a.host, a.model, [{"role": "user", "content": mk()}],
                                                {"num_predict": 4}, think)
                res[v].append(t * 1000)
        ma, mb = statistics.median(res["A"]), statistics.median(res["B"])
        print(f"{pname:<7} A {ma:7.1f} ms (p10 {sorted(res['A'])[a.n // 10]:.1f})   "
              f"B {mb:7.1f} ms (p10 {sorted(res['B'])[a.n // 10]:.1f})   B-A {mb - ma:+.1f} ms")


if __name__ == "__main__":
    main()
