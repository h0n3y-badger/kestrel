#!/usr/bin/env python3
"""Load MODEL at several num_ctx values and record what actually lands where.

  ctx_sweep.py MODEL --ctx 4096,16384,32768,65536 [--options JSON] [--label L]

Prints /api/ps size and size_vram (CPU spill = size - size_vram) and the
nvidia-smi delta, next to Ollama's PredictServerVRAM-style f16 KV estimate
from /api/show metadata.
"""
import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from olbench import post, get, gpu_mem_used_mib  # noqa: E402
from load_probe import unload_all  # noqa: E402


def kv_bytes_f16(info, ctx):
    arch = info["general.architecture"]
    layers = info[f"{arch}.block_count"]
    heads = info[f"{arch}.attention.head_count"]
    heads_kv = info[f"{arch}.attention.head_count_kv"]
    heads = max(heads) if isinstance(heads, list) else heads
    heads_kv = min(heads_kv) if isinstance(heads_kv, list) else heads_kv
    k_len = info.get(f"{arch}.attention.key_length") or info[f"{arch}.embedding_length"] // heads
    v_len = info.get(f"{arch}.attention.value_length") or k_len
    return layers * heads_kv * (k_len + v_len) * ctx * 2


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("model")
    ap.add_argument("--host", default="http://127.0.0.1:11435")
    ap.add_argument("--ctx", default="4096,16384,32768,65536")
    ap.add_argument("--options", default="{}")
    ap.add_argument("--label", default="")
    ap.add_argument("--json")
    a = ap.parse_args()
    info = post(a.host, "/api/show", {"model": a.model})["model_info"]

    unload_all(a.host, [a.model])
    base = gpu_mem_used_mib()
    print(f"{'label':<12} {'ctx':>7} {'GPU GB':>7} {'CPU GB':>7} {'smi +GB':>8} {'naive f16 KV GB':>16}")
    for ctx in map(int, a.ctx.split(",")):
        unload_all(a.host, [a.model])
        try:
            post(a.host, "/api/generate", {"model": a.model, "keep_alive": "5m",
                                           "options": {**json.loads(a.options), "num_ctx": ctx}})
        except Exception as e:
            print(f"{a.label:<12} {ctx:>7} load failed: {e}")
            continue
        ps = next(m for m in get(a.host, "/api/ps")["models"] if m["name"] == a.model)
        row = {"label": a.label, "model": a.model, "ctx": ctx, "size": ps["size"], "size_vram": ps["size_vram"],
               "smi_delta_mib": gpu_mem_used_mib() - base, "naive_kv_f16": kv_bytes_f16(info, ctx)}
        print(f"{a.label:<12} {ctx:>7} {ps['size_vram'] / 1e9:>7.2f} {(ps['size'] - ps['size_vram']) / 1e9:>7.2f} "
              f"{row['smi_delta_mib'] / 1024:>8.2f} {row['naive_kv_f16'] / 1e9:>16.2f}", flush=True)
        if a.json:
            with open(a.json, "a") as f:
                f.write(json.dumps(row) + "\n")
    unload_all(a.host, [a.model])


if __name__ == "__main__":
    main()
