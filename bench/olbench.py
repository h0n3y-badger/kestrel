#!/usr/bin/env python3
"""Small Ollama benchmark: prompt-processing tok/s, generation tok/s, TTFT, load time.

Stdlib only. Talks to any Ollama server (default http://127.0.0.1:11434).

  olbench.py MODEL [MODEL...] [--host URL] [--options JSON] [--runs N]
             [--pp-tokens N] [--gen-tokens N] [--label NAME] [--json OUT]

Every prompt starts with a random nonce, so no request can reuse the KV cache of
an earlier one; prompt-processing numbers are always a full cold prefill.
"""
import argparse
import json
import random
import statistics
import subprocess
import sys
import time
import urllib.request

FILLER_SRC = "/usr/lib/python3.14/argparse.py"


def post(host, path, body, stream=False, timeout=900):
    req = urllib.request.Request(
        host + path, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"}
    )
    resp = urllib.request.urlopen(req, timeout=timeout)
    if not stream:
        return json.loads(resp.read())
    return resp


def get(host, path):
    return json.loads(urllib.request.urlopen(host + path, timeout=30).read())


def filler(chars):
    with open(FILLER_SRC, encoding="utf-8") as f:
        text = f.read()
    while len(text) < chars:
        text += text
    return text[:chars]


def nonce():
    return "session-%08x" % random.getrandbits(32)


EXTRA = {}  # top-level request fields applied to every chat request (e.g. truncate)


def chat_stream(host, model, messages, options, think, keep_alive="30m"):
    """Stream one /api/chat request; return (ttft_s, wall_s, final_chunk)."""
    body = {"model": model, "messages": messages, "stream": True, "options": options, "keep_alive": keep_alive, **EXTRA}
    if think is not None:
        body["think"] = think
    t0 = time.perf_counter()
    ttft = None
    final = None
    with post(host, "/api/chat", body, stream=True) as resp:
        for line in resp:
            chunk = json.loads(line)
            if "error" in chunk:
                raise RuntimeError(chunk["error"])
            msg = chunk.get("message", {})
            if ttft is None and (msg.get("content") or msg.get("thinking")):
                ttft = time.perf_counter() - t0
            if chunk.get("done"):
                final = chunk
    return ttft, time.perf_counter() - t0, final


def rate(count, dur_ns):
    return count / (dur_ns / 1e9) if count and dur_ns else float("nan")


def pp_rate(fin):
    # prompt_eval_count includes cached tokens; prompt_eval_duration covers only the uncached ones.
    return rate(fin.get("prompt_eval_count", 0) - fin.get("prompt_eval_cached_count", 0), fin.get("prompt_eval_duration"))


def tg_rate(fin):
    # The first generated token comes out of the prompt batch; eval_duration covers the other n-1.
    if fin.get("eval_count", 0) < 16:
        return None  # stopped almost at once (EOS): no usable rate
    return rate(fin.get("eval_count", 0) - 1, fin.get("eval_duration"))


def med(xs):
    xs = [x for x in xs if x is not None]
    return statistics.median(xs) if xs else float("nan")


def unload(host, model):
    post(host, "/api/generate", {"model": model, "keep_alive": 0})
    for _ in range(100):
        if not any(m["name"] == model for m in get(host, "/api/ps")["models"]):
            return
        time.sleep(0.1)


def gpu_mem_used_mib():
    try:
        out = subprocess.run(
            ["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
            capture_output=True, text=True, timeout=10,
        ).stdout
        return int(out.split()[0])
    except Exception:
        return None


def bench_model(host, model, options, runs, pp_tokens, gen_tokens, think, tg_depth=0, tg_task="story"):
    res = {"model": model, "options": options, "think": think}

    # Cold load: unload, then time an empty generate (which loads the model and returns).
    unload(host, model)
    t0 = time.perf_counter()
    r = post(host, "/api/generate", {"model": model, "options": options, "keep_alive": "30m"})
    res["load_s"] = time.perf_counter() - t0
    res["load_duration_s"] = r.get("load_duration", 0) / 1e9
    ps = [m for m in get(host, "/api/ps")["models"] if m["name"] == model]
    if ps:
        res["size_bytes"] = ps[0].get("size")
        res["size_vram_bytes"] = ps[0].get("size_vram")
        res["context_length"] = ps[0].get("context_length")
    res["gpu_mem_used_mib"] = gpu_mem_used_mib()

    # Warm-up so first-call allocations / graph capture don't land in the measurements.
    chat_stream(host, model, [{"role": "user", "content": nonce() + " Say hi."}],
                {**options, "num_predict": 8}, think)

    # ~3.6 chars per token for Python source; calibrate from the first run.
    pp_chars = int(pp_tokens * 3.6)
    pp, tg, ttft, pp_counts, tg_counts = [], [], [], [], []
    ttft_turn2, turn2_prefill = [], []
    for _ in range(runs):
        # Prompt processing: long prompt, generate 1 token.
        msgs = [{"role": "user", "content": nonce() + "\n" + filler(pp_chars) + "\nSummarize the code above."}]
        t, wall, fin = chat_stream(host, model, msgs, {**options, "num_predict": 1}, think)
        pp.append(pp_rate(fin))
        pp_counts.append(fin.get("prompt_eval_count"))

        # Follow-up turn on the same long prefix: shows whether the KV cache is reused.
        msgs += [{"role": "assistant", "content": "It is an argument parser."},
                 {"role": "user", "content": "Name one class it defines."}]
        t, wall, fin = chat_stream(host, model, msgs, {**options, "num_predict": 16}, think)
        ttft_turn2.append(t)
        turn2_prefill.append(fin.get("prompt_eval_count", 0) - fin.get("prompt_eval_cached_count", 0))

        # TTFT: medium prompt (~1/4 of pp prompt), first visible token (content or thinking).
        msgs = [{"role": "user", "content": nonce() + "\n" + filler(pp_chars // 4) + "\nIn one sentence, what is this?"}]
        t, wall, fin = chat_stream(host, model, msgs, {**options, "num_predict": 16}, think)
        ttft.append(t)

        # Generation: short prompt, long output.
        depth = ("\n" + filler(int(tg_depth * 3.6)) + "\nIgnore the code above. ") if tg_depth else " "
        if tg_task == "code":
            # Mostly copies its input: the case n-gram speculative decoding is built for.
            ask = ("Rewrite the code above in full, unchanged except that every `self` parameter is renamed "
                   "to `this`. Output only the code.")
            msgs = [{"role": "user", "content": nonce() + "\n" + filler(6000) + "\n" + ask}]
        else:
            msgs = [{"role": "user", "content": nonce() + depth + "Write a long, detailed story about a lighthouse keeper. Do not stop early."}]
        t, wall, fin = chat_stream(host, model, msgs, {**options, "num_predict": gen_tokens}, think)
        tg.append(tg_rate(fin))
        tg_counts.append(fin.get("eval_count"))

    res.update({
        "pp_tok_s": med(pp), "pp_all": pp, "pp_prompt_tokens": pp_counts,
        "tg_tok_s": med(tg), "tg_all": tg, "tg_tokens": tg_counts,
        "ttft_s": med(ttft), "ttft_all": ttft,
        "ttft_turn2_s": med(ttft_turn2), "turn2_prefill_tokens": turn2_prefill,
    })
    return res


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("models", nargs="+")
    ap.add_argument("--host", default="http://127.0.0.1:11434")
    ap.add_argument("--options", default="{}", help="JSON object of Ollama options")
    ap.add_argument("--think", default=None, help="true/false/low/medium/high (omit = model default)")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--pp-tokens", type=int, default=4000)
    ap.add_argument("--gen-tokens", type=int, default=256)
    ap.add_argument("--tg-depth", type=int, default=0, help="approx. tokens of context before the generation test")
    ap.add_argument("--tg-task", choices=["story", "code"], default="story")
    ap.add_argument("--truncate", choices=["true", "false"], help="send top-level truncate (default: omit)")
    ap.add_argument("--label", default="")
    ap.add_argument("--json", help="append results as JSON lines to this file")
    a = ap.parse_args()

    options = json.loads(a.options)
    if a.truncate:
        EXTRA["truncate"] = a.truncate == "true"
    think = {"true": True, "false": False}.get(a.think, a.think)
    print(f"{'label':<14} {'model':<28} {'pp t/s':>8} {'tg t/s':>7} {'ttft s':>7} {'turn2 s':>8} {'t2 pf':>6} "
          f"{'load s':>7} {'GPU GB':>7} {'CPU GB':>7} {'ctx':>6}")
    for model in a.models:
        r = bench_model(a.host, model, options, a.runs, a.pp_tokens, a.gen_tokens, think, a.tg_depth, a.tg_task)
        r["label"] = a.label
        vram = (r.get("size_vram_bytes") or 0) / 1e9
        cpu = ((r.get("size_bytes") or 0) - (r.get("size_vram_bytes") or 0)) / 1e9
        print(f"{a.label:<14} {model[-28:]:<28} {r['pp_tok_s']:>8.0f} {r['tg_tok_s']:>7.1f} {r['ttft_s']:>7.3f} "
              f"{r['ttft_turn2_s']:>8.3f} {statistics.median(r['turn2_prefill_tokens']):>6.0f} "
              f"{r['load_s']:>7.2f} {vram:>7.2f} {cpu:>7.2f} {r.get('context_length') or 0:>6}", flush=True)
        if a.json:
            with open(a.json, "a") as f:
                f.write(json.dumps(r) + "\n")


if __name__ == "__main__":
    sys.exit(main())
