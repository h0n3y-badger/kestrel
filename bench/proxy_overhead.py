#!/usr/bin/env python3
"""Measure Ollama's own overhead: the same raw prompt, greedy, through Ollama and
through llama-server run directly with the flags Ollama used.

  proxy_overhead.py MODEL [--host URL] [--runs N] [--n 256]

The direct llama-server gets the exact command line Ollama logged for MODEL
(from the bench server log), on port 11436. Ollama's copy is unloaded first so
both never share VRAM.
"""
import argparse
import json
import os
import re
import shlex
import statistics
import subprocess
import time
import urllib.request

LOG = os.path.expanduser("~/.local/share/kestrel-bench/serve.log")
PROMPT = "The lighthouse keeper climbed the stairs for the last time. He had kept the light for forty years, and"
DIRECT_PORT = 11436


def post(url, body):
    req = urllib.request.Request(url, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
    return urllib.request.urlopen(req, timeout=900)


def logged_cmd(blob):
    cmd = None
    with open(LOG) as f:
        for line in f:
            m = re.search(r'msg="starting llama-server" cmd="([^"]*)"', line)
            if m and blob in m.group(1):
                cmd = m.group(1)
    if not cmd:
        raise SystemExit(f"no llama-server command for {blob} in {LOG}; load the model on the bench server first")
    args = shlex.split(cmd)
    i = args.index("--port")
    args[i + 1] = str(DIRECT_PORT)
    return args


def blob_of(host, model):
    show = json.loads(post(host + "/api/show", {"model": model}).read())
    m = re.search(r"^FROM (\S+)", show["modelfile"], re.M)
    return os.path.basename(m.group(1))


def stream_times(resp, parse):
    """Return (t_first, t_last, n_chunks, final) for a streamed response."""
    t_first = t_last = None
    n = 0
    final = None
    for raw in resp:
        tok, done, obj = parse(raw)
        now = time.perf_counter()
        if tok:
            n += 1
            t_first = t_first or now
            t_last = now
        if done:
            final = obj
    return t_first, t_last, n, final


def via_ollama(host, model, n):
    def parse(raw):
        obj = json.loads(raw)
        return obj.get("response"), obj.get("done"), obj
    body = {"model": model, "prompt": PROMPT, "raw": True, "stream": True, "keep_alive": "30m",
            "options": {"temperature": 0, "num_predict": n, "seed": 1}}
    t0 = time.perf_counter()
    tf, tl, cnt, fin = stream_times(post(host + "/api/generate", body), parse)
    return {"ttft": tf - t0, "client_tps": (cnt - 1) / (tl - tf), "chunks": cnt,
            "server_tps": fin["eval_count"] / (fin["eval_duration"] / 1e9)}


def via_direct(n):
    def parse(raw):
        raw = raw.strip()
        if not raw.startswith(b"data: "):
            return None, False, None
        obj = json.loads(raw[6:])
        return obj.get("content"), obj.get("stop"), obj
    body = {"prompt": PROMPT, "n_predict": n, "stream": True, "temperature": 0, "seed": 1, "cache_prompt": True}
    t0 = time.perf_counter()
    tf, tl, cnt, fin = stream_times(post(f"http://127.0.0.1:{DIRECT_PORT}/completion", body), parse)
    return {"ttft": tf - t0, "client_tps": (cnt - 1) / (tl - tf), "chunks": cnt,
            "server_tps": fin["timings"]["predicted_per_second"]}


def summarize(name, rows):
    med = {k: statistics.median(r[k] for r in rows) for k in rows[0]}
    print(f"{name:<8} ttft {med['ttft']*1000:7.1f} ms   client {med['client_tps']:7.1f} tok/s   "
          f"server {med['server_tps']:7.1f} tok/s   chunks {med['chunks']:.0f}")
    return med


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("model")
    ap.add_argument("--host", default="http://127.0.0.1:11435")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--n", type=int, default=256)
    a = ap.parse_args()

    # Load through Ollama once so its command line is in the log, then measure it.
    via_ollama(a.host, a.model, 4)
    args = logged_cmd(blob_of(a.host, a.model))
    oll = [via_ollama(a.host, a.model, a.n) for _ in range(a.runs)]
    post(a.host + "/api/generate", {"model": a.model, "keep_alive": 0}).read()
    time.sleep(2)

    env = dict(os.environ, LD_LIBRARY_PATH="/usr/lib/ollama:/usr/lib/ollama/cuda_v13",
               GGML_BACKEND_PATH="/usr/lib/ollama/cuda_v13/libggml-cuda.so")
    proc = subprocess.Popen(args, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(600):
            try:
                if json.loads(urllib.request.urlopen(f"http://127.0.0.1:{DIRECT_PORT}/health", timeout=1).read()).get("status") == "ok":
                    break
            except Exception:
                pass
            time.sleep(0.1)
        via_direct(4)
        direct = [via_direct(a.n) for _ in range(a.runs)]
    finally:
        proc.terminate()
        proc.wait()

    print(a.model)
    o = summarize("ollama", oll)
    d = summarize("direct", direct)
    print(f"overhead: ttft {1000*(o['ttft']-d['ttft']):+.1f} ms, client tok/s {100*(o['client_tps']/d['client_tps']-1):+.1f}%")


if __name__ == "__main__":
    main()
