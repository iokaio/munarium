#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""CPU-indicative pilot: score fixed BM25 candidate lists with Lens rerankers.

Reads the public I3 pilot fixture and the Server repository files it selects
(read-only, through `git show` of a recorded commit), builds deterministic
BM25 candidate lists, then starts the real Lens binary once per reranker on
loopback and posts the same lists to `/v1/rerank`. It reports nDCG@10,
MRR@10 and recall@10 per family and per-model load time, latency and peak
memory. Nothing here is held-out qualification.

Protocols:
  chunk   candidates are the top 20 `para@1` chunks (max_chars 800) of the
          family corpus, as the Server would send them.
  file8k  candidates are the top 20 whole files, each cut to 8,192 bytes (the
          Server's default max_document_bytes), on the first query of each
          family by default (--file-stride). This protocol is a latency and
          truncation probe, not a quality comparison. It exercises long inputs and per-model truncation.

Usage (Windows or Linux; the binary uses the default `gte` feature):
  python scripts/rerank_eval.py --server-repo <server-checkout> \
      --binary target/release/munarium-lens --models <bundle-directory> \
      --out results.json

The fixture and bundles stay outside this repository. Only synthetic or public
text is used; no request text is logged. Lens is served over HTTPS with a
throwaway certificate set generated for the run by `generate_tls.py`, which
needs `openssl` on PATH.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
import fnmatch
import json
import math
import os
import re
import ssl
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

from generate_tls import generate

CANDIDATES = 20
DOCUMENT_BYTES = 8192
CHUNK_CHARS = 800
BM25_K1, BM25_B = 1.2, 0.75
FILE_STRIDE = 36  # the long-document protocol takes query 0, 36, ... of a family

# name, bundle directory, backend, max input tokens (the operator limit)
ARMS = [
    ("gte-reranker-modernbert-base-f16", "gte-reranker-modernbert-base-f16", "gte", 4096),
]


def glob_match(path, pattern):
    def match(parts, pats):
        if not pats:
            return not parts
        if pats[0] == "**":
            return any(match(parts[i:], pats[1:]) for i in range(len(parts) + 1))
        return bool(parts) and fnmatch.fnmatchcase(parts[0], pats[0]) and match(parts[1:], pats[1:])

    return match(path.split("/"), pattern.split("/"))


def git(repo, *args):
    return subprocess.run(["git", "-C", repo, *args], capture_output=True, check=True).stdout


def corpus(repo, commit, spec):
    tracked = git(repo, "ls-tree", "-r", "--name-only", "-z", commit).decode().split("\0")
    files = sorted(
        p
        for p in tracked
        if p
        and any(glob_match(p, g) for g in spec["include"])
        and not any(glob_match(p, g) for g in spec.get("exclude", []))
        and not Path(p).name.startswith("i3_")
    )
    out = {}
    for path in files:
        out[path] = git(repo, "show", f"{commit}:{path}").replace(b"\r\n", b"\n").decode("utf-8")
    return out


def chunk_text(text, max_chars):
    """The Server's `para@1` chunker (munarium-retrieval-pg chunk_text), ported."""
    chunks, current = [], ""
    for para in (p.strip() for p in text.split("\n\n")):
        if not para:
            continue
        if current and len(current.encode()) + len(para.encode()) + 2 > max_chars:
            chunks.append(current)
            current = ""
        current = current + "\n\n" + para if current else para
        while len(current.encode()) > max_chars:
            raw = current.encode()
            cut = max_chars
            while cut > 0 and (raw[cut] & 0xC0) == 0x80:
                cut -= 1
            cut = cut or len(current[0].encode())
            chunks.append(raw[:cut].decode())
            current = raw[cut:].decode()
    if current:
        chunks.append(current)
    return chunks


def tokens(text):
    return re.findall(r"[a-z0-9]+", text.lower().replace("_", " "))


class Bm25:
    def __init__(self, docs):
        self.tf = [{} for _ in docs]
        df = {}
        for i, doc in enumerate(docs):
            for t in tokens(doc):
                self.tf[i][t] = self.tf[i].get(t, 0) + 1
        self.len = [sum(tf.values()) for tf in self.tf]
        self.avg = sum(self.len) / max(len(docs), 1)
        for tf in self.tf:
            for t in tf:
                df[t] = df.get(t, 0) + 1
        n = len(docs)
        self.idf = {t: math.log(1 + (n - d + 0.5) / (d + 0.5)) for t, d in df.items()}

    def top(self, query, k):
        qt = set(tokens(query))
        scored = []
        for i, tf in enumerate(self.tf):
            norm = BM25_K1 * (1 - BM25_B + BM25_B * self.len[i] / self.avg)
            s = sum(self.idf[t] * tf[t] * (BM25_K1 + 1) / (tf[t] + norm) for t in qt if t in tf)
            scored.append((-s, i))
        scored.sort()
        return [i for s, i in scored[:k] if s < 0] if k else []


def ranked_files(paths):
    seen, out = set(), []
    for p in paths:
        if p not in seen:
            seen.add(p)
            out.append(p)
    return out


def recall_at(ranked, rel, k):
    return sum(1 for p in ranked[:k] if rel.get(p, 0) > 0) / sum(1 for g in rel.values() if g > 0)


def ndcg_at(ranked, rel, k):
    dcg = sum((2 ** rel.get(p, 0) - 1) / math.log2(r + 2) for r, p in enumerate(ranked[:k]))
    ideal = sorted(rel.values(), reverse=True)[:k]
    return dcg / sum((2**g - 1) / math.log2(r + 2) for r, g in enumerate(ideal))


def mrr_at(ranked, rel, k):
    for r, p in enumerate(ranked[:k]):
        if rel.get(p, 0) > 0:
            return 1 / (r + 1)
    return 0.0


def nearest_rank(values, q):
    ordered = sorted(values)
    return ordered[math.ceil(len(ordered) * q) - 1] if ordered else None


def cut_bytes(text, limit):
    raw = text.encode()
    if len(raw) <= limit:
        return text
    return raw[:limit].decode("utf-8", errors="ignore")


def build_lists(fixture, repo, commit):
    """Per protocol, per query: candidate documents and their file paths."""
    lists = {"chunk": [], "file8k": []}
    for family, spec in fixture["families"].items():
        files = corpus(repo, commit, spec)
        chunks = [(p, c) for p, t in files.items() for c in chunk_text(t, CHUNK_CHARS)]
        chunk_index = Bm25([c for _, c in chunks])
        paths = list(files)
        file_index = Bm25(list(files.values()))
        queries = [q for q in fixture["queries"] if q["family"] == family]
        for n, q in enumerate(queries):
            top = chunk_index.top(q["query"], CANDIDATES)
            lists["chunk"].append(
                {"id": q["id"], "family": family, "query": q["query"], "relevant": q["relevant"],
                 "paths": [chunks[i][0] for i in top], "documents": [chunks[i][1] for i in top]}
            )
            if n % FILE_STRIDE == 0:
                top = file_index.top(q["query"], CANDIDATES)
                lists["file8k"].append(
                    {"id": q["id"], "family": family, "query": q["query"], "relevant": q["relevant"],
                     "paths": [paths[i] for i in top],
                     "documents": [cut_bytes(files[paths[i]], DOCUMENT_BYTES) for i in top]}
                )
    return lists


def peak_rss(pid):
    if os.name == "nt":
        import ctypes
        from ctypes import wintypes

        class Counters(ctypes.Structure):
            _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD)] + [
                (n, ctypes.c_size_t)
                for n in ("PeakWorkingSetSize", "WorkingSetSize", "QuotaPeakPagedPoolUsage",
                          "QuotaPagedPoolUsage", "QuotaPeakNonPagedPoolUsage",
                          "QuotaNonPagedPoolUsage", "PagefileUsage", "PeakPagefileUsage")
            ]

        kernel, psapi = ctypes.windll.kernel32, ctypes.windll.psapi
        kernel.OpenProcess.restype = wintypes.HANDLE
        handle = kernel.OpenProcess(0x1010, False, pid)
        counters = Counters()
        counters.cb = ctypes.sizeof(counters)
        psapi.GetProcessMemoryInfo(wintypes.HANDLE(handle), ctypes.byref(counters), counters.cb)
        kernel.CloseHandle(wintypes.HANDLE(handle))
        return counters.PeakWorkingSetSize
    with open(f"/proc/{pid}/status") as status:
        for line in status:
            if line.startswith("VmHWM:"):
                return int(line.split()[1]) * 1024
    return None


# The run's certificate set and the client context that trusts only its CA.
TLS_FILES = None
TLS_CONTEXT = None


def post(url, body, timeout=1800):
    request = urllib.request.Request(
        url, json.dumps(body).encode(), {"content-type": "application/json"}
    )
    start = time.perf_counter()
    with urllib.request.urlopen(request, timeout=timeout, context=TLS_CONTEXT) as response:
        data = json.load(response)
    return data, time.perf_counter() - start


def serve(binary, models, arm, port):
    name, bundle, backend, max_tokens = arm
    directory = Path(models) / bundle
    manifest = directory / "lens-manifest.json"
    import hashlib

    digest = hashlib.sha256(manifest.read_bytes()).hexdigest()
    env = dict(os.environ, LENS_HOST="127.0.0.1", LENS_PORT=str(port),
               LENS_RERANKING_BACKEND=backend, LENS_RERANKING_ARTIFACTS=str(directory),
               LENS_RERANKING_MANIFEST_SHA256=digest, LENS_MAX_INPUT_TOKENS=str(max_tokens),
               LENS_MAX_BATCH_TOKENS=str(max_tokens * CANDIDATES), LENS_MAX_ITEMS="64",
               LENS_MAX_BODY_BYTES=str(8 * 1024 * 1024),
               LENS_TLS_CERT_FILE=str(TLS_FILES["lens.crt"]),
               LENS_TLS_KEY_FILE=str(TLS_FILES["lens.key"]))
    started = time.perf_counter()
    process = subprocess.Popen([binary], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    url = f"https://localhost:{port}"
    while True:
        if process.poll() is not None:
            raise SystemExit(f"{name}: lens exited during load")
        try:
            with urllib.request.urlopen(url + "/readyz", timeout=2, context=TLS_CONTEXT) as r:
                if r.status == 200:
                    return process, url, time.perf_counter() - started
        except Exception:
            time.sleep(0.2)


def rerank_arm(binary, models, arm, port, lists, protocol, concurrency):
    name = arm[0]
    process, url, load = serve(binary, models, arm, port)
    out = {"load_seconds": load}
    try:
        first = lists["chunk"][0]
        post(url + "/v1/rerank", {"model": name, "query": first["query"], "documents": first["documents"][:2]})
        items = lists[protocol]
        def score_one(item):
            data, seconds = post(url + "/v1/rerank", {"model": name, "query": item["query"], "documents": item["documents"]})
            return seconds, [r["index"] for r in data["results"]]

        latencies, rows = [], []
        with ThreadPoolExecutor(max_workers=concurrency) as executor:
            for seconds, order in executor.map(score_one, items):
                latencies.append(seconds)
                rows.append(order)
                print(f"  {name} {protocol} {len(latencies)}/{len(items)} {seconds:.1f}s", file=sys.stderr, flush=True)
        out.update(orders=rows, latencies=latencies, documents=[len(i["documents"]) for i in items])
        out["peak_rss_bytes"] = peak_rss(process.pid)
    finally:
        process.kill()
        process.wait()
    return out


def report(lists, orders_by_arm):
    table = {}
    for protocol, items in lists.items():
        for arm, orders in orders_by_arm[protocol].items():
            for family in ("docs", "code"):
                scores = {"ndcg10": [], "mrr10": [], "recall10": []}
                for item, order in zip(items, orders):
                    if item["family"] != family:
                        continue
                    ranked = ranked_files([item["paths"][i] for i in order])
                    scores["ndcg10"].append(ndcg_at(ranked, item["relevant"], 10))
                    scores["mrr10"].append(mrr_at(ranked, item["relevant"], 10))
                    scores["recall10"].append(recall_at(ranked, item["relevant"], 10))
                table[f"{protocol}/{family}/{arm}"] = {
                    "n": len(scores["ndcg10"]),
                    **{k: sum(v) / len(v) for k, v in scores.items()},
                }
    return table


def main():
    global FILE_STRIDE, TLS_FILES, TLS_CONTEXT
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    parser.add_argument("--server-repo", required=True)
    parser.add_argument("--commit", default="HEAD")
    parser.add_argument("--fixture", default="scripts/i3_pilot_fixture.json")
    parser.add_argument("--binary", required=True)
    parser.add_argument("--models", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--port", type=int, default=18741)
    parser.add_argument("--only", nargs="*", help="arm names to run")
    parser.add_argument("--file-stride", type=int, default=FILE_STRIDE)
    parser.add_argument("--chunk-only", action="store_true")
    parser.add_argument("--concurrency", type=int, choices=range(1, 5), default=1)
    args = parser.parse_args()
    FILE_STRIDE = args.file_stride
    tls_directory = tempfile.TemporaryDirectory()
    TLS_FILES = generate(Path(tls_directory.name) / "tls", days=2)
    TLS_CONTEXT = ssl.create_default_context(cafile=str(TLS_FILES["ca.crt"]))

    commit = git(args.server_repo, "rev-parse", args.commit).decode().strip()
    fixture = json.loads(git(args.server_repo, "show", f"{commit}:{args.fixture}").decode())
    lists = build_lists(fixture, args.server_repo, commit)
    if args.chunk_only:
        lists.pop("file8k")
    print(f"server commit {commit}; "
          + ", ".join(f"{p}: {len(v)} queries" for p, v in lists.items()), file=sys.stderr)

    # One raw file per arm and protocol: a finished run is reused, so a long arm
    # can be run on its own and the report rebuilt from whatever is present.
    raw_dir = Path(args.out).with_suffix(".raw")
    raw_dir.mkdir(exist_ok=True)
    for number, arm in enumerate(ARMS):
        for protocol in lists:
            path = raw_dir / f"{arm[0]}.{protocol}.json"
            if path.exists() or (args.only and arm[0] not in args.only):
                continue
            print(f"running {arm[0]} {protocol}", file=sys.stderr, flush=True)
            path.write_text(json.dumps(rerank_arm(args.binary, args.models, arm, args.port + number, lists, protocol, args.concurrency)))

    orders = {p: {"none (BM25)": [list(range(len(i["documents"]))) for i in items]} for p, items in lists.items()}
    runs = {}
    for arm in ARMS:
        for protocol, items in lists.items():
            path = raw_dir / f"{arm[0]}.{protocol}.json"
            if not path.exists():
                continue
            raw = json.loads(path.read_text())
            orders[protocol][arm[0]] = raw["orders"]
            run = runs.setdefault(arm[0], {"latency": {}})
            run["latency"][protocol] = {
                "requests": len(raw["latencies"]),
                "p50_request_s": nearest_rank(raw["latencies"], 0.5),
                "p95_request_s": nearest_rank(raw["latencies"], 0.95),
                "p50_pair_ms": nearest_rank([s / d * 1000 for s, d in zip(raw["latencies"], raw["documents"])], 0.5),
                "p95_pair_ms": nearest_rank([s / d * 1000 for s, d in zip(raw["latencies"], raw["documents"])], 0.95),
                "load_seconds": raw["load_seconds"],
                "peak_rss_bytes": raw["peak_rss_bytes"],
            }
    Path(args.out).write_text(
        json.dumps({"server_commit": commit, "bm25": {"k1": BM25_K1, "b": BM25_B},
                    "metrics": report(lists, orders), "runs": runs}, indent=1)
    )


if __name__ == "__main__":
    main()
