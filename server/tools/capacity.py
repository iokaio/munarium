# SPDX-License-Identifier: Apache-2.0
"""Measure a named capacity workload on a disposable Munarium deployment."""

import argparse
import base64
import contextlib
import hashlib
import http.client
import ipaddress
import json
import math
import os
import platform
import re
import secrets
import threading
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from time import monotonic as clock
from urllib.parse import urlencode, urlsplit

FILE = Path(__file__).with_name("capacity.json")
SIZES = (
    "tenants",
    "users",
    "collections",
    "documents",
    "chunks",
    "rps",
    "matrix_sources",
)
NAMES = ("smoke", "small", "medium", "large")
OBJECTIVES = (
    "p95_ms",
    "p99_ms",
    "error_per_mille",
    "freshness_ms",
    "neighbor_ratio",
    "typed_overload",
    "lost_audit",
    "failed_assertions",
)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def canonical(data):
    return json.dumps(
        data, sort_keys=True, separators=(",", ":"), ensure_ascii=False, allow_nan=False
    ).encode()


def unique(pairs):
    if len(dict(pairs)) != len(pairs):
        raise ValueError("duplicate member")
    return dict(pairs)


def keys(obj, expected):
    if not isinstance(obj, dict) or set(obj) != set(expected):
        raise ValueError("unexpected or missing member")


def load(name, raw=None):
    root = json.loads(
        FILE.read_bytes() if raw is None else raw, object_pairs_hook=unique
    )
    keys(root, ("schema", "seed", "cases"))
    keys(root["cases"], NAMES)
    if (
        type(root["schema"]) is not int
        or root["schema"] != 1
        or type(root["seed"]) is not int
        or name not in NAMES
    ):
        raise ValueError("unknown schema, workload or seed")
    for label, row in root["cases"].items():
        keys(row, (*SIZES, "seconds", "objectives"))
        goals = row["objectives"]
        keys(goals, () if label == "smoke" else OBJECTIVES)
        for key in (*SIZES, "seconds"):
            if type(row[key]) is not int or row[key] < int(key != "matrix_sources"):
                raise ValueError("invalid size")
        t, u, c, d, h, r, _ = (row[k] for k in SIZES)
        if u < 2 * t or c < 2 * t or d < c or h != d * 10 or r < t:
            raise ValueError("inconsistent workload")
        for k, v in goals.items():
            if k == "typed_overload":
                if v is not True:
                    raise ValueError("expected typed overload")
            elif (
                type(v) not in (int, float)
                or not 0 <= v < 1e12
                or k in ("lost_audit", "failed_assertions")
                and v != 0
            ):
                raise ValueError("invalid objective")
    return dict(
        root["cases"][name], name=name, seed=root["seed"], schema=root["schema"]
    )


def document(seed, n):
    # Blank lines and the 256-byte paragraph budget force ten para@1 chunks.
    return b"\n\n".join(
        (
            f"Parcel {piece} folio {n:06d} orchard cedar harvest. Route "
            + sha(f"{seed}/{n}/{piece}".encode())
            + " carries fictional seed stock to the eastern greenhouse for inspection and cataloguing."
        ).encode()
        for piece in range(10)
    )


def target(url, allow):
    parsed = urlsplit(url)
    host = parsed.hostname
    if (
        not host
        or parsed.username is not None
        or parsed.path not in ("", "/")
        or parsed.query
        or parsed.fragment
        or parsed.scheme not in ("http", "https")
        or parsed.port == 0
    ):
        raise ValueError("expected an HTTP origin")
    try:
        local = ipaddress.ip_address(host).is_loopback
    except ValueError:
        local = host == "localhost"
    if not local and (host != allow or parsed.scheme != "https"):
        raise ValueError("name the HTTPS host explicitly")
    return parsed


class Problem(Exception):
    def __init__(self, status, slug, detail=""):
        super().__init__(status, slug)
        self.detail = detail
        self.status = status
        self.slug = slug


class Broken(Exception):
    """Only fixed, content-free check names can reach a receipt."""


def require(ok, rule):
    if not ok:
        raise Broken(rule)


ERRORS = ("failed", "timed_out", "quota_refused", "connection_error")


def summary(rows):
    counts = Counter(r["outcome"] for r in rows)
    good = sorted(r["ms"] for r in rows if r["outcome"] == "completed")
    result = {
        "offered": len(rows),
        "started": len(rows) - counts["not_started"],
        "samples": len(good),
    }
    for key in ("completed", "refused", *ERRORS, "not_started"):
        result[key] = counts[key]
    for p, minimum in ((50, 2), (95, 20), (99, 100)):
        result[f"p{p}_ms"] = (
            good[math.ceil(len(good) * p / 100) - 1] if len(good) >= minimum else None
        )
    return result


def offer(rows, phase, sequence, rate, seconds, request):
    """Each deadline belongs to the original schedule, even after a stall."""
    start = clock()
    slots = []

    def run(row, i, due):
        began = clock()
        row["delay_ms"] = max(0, began - due) * 1000
        if began - due >= 1 / rate:
            return
        row["outcome"] = "failed"
        row["start"] = began
        try:
            duration = request(row["tenant"], i)
            if duration is not None:
                row["ms"] = duration
            row["outcome"] = "completed"
        except Problem as e:
            row["status"] = e.status
            if (
                (e.status, e.slug) == (503, "overloaded")
                or phase == "restart"
                and (e.status, e.slug) == (409, "head-conflict")
            ):
                row.update(outcome="refused", slug=e.slug)
            elif (e.status, e.slug) == (429, "quota-exceeded"):
                row.update(outcome="quota_refused", slug=e.slug)
        except TimeoutError:
            row["outcome"] = "timed_out"
        except ConnectionError:
            row["outcome"] = "connection_error"
        except Broken as e:
            row["rule"] = str(e)
        except (OSError, http.client.HTTPException, ValueError):
            pass
        finally:
            row.setdefault("ms", (clock() - began) * 1000)

    with ThreadPoolExecutor(max_workers=min(128, rate * 3)) as pool:
        for i in range(rate * seconds):
            tenant = sequence[i % len(sequence)]
            row = {
                "id": len(rows),
                "phase": phase,
                "tenant": tenant,
                "outcome": "not_started",
            }
            rows.append(row)
            due = start + i / rate
            now = clock()
            if now > due + 1 / rate:
                row["delay_ms"] = (now - due) * 1000
                continue
            if due > now:
                time.sleep(due - now)
            slots.append(pool.submit(run, row, i, due))
        for future in slots:
            future.result()
    return max(seconds, clock() - start)


SEARCH = "/v1.2/search"
QUERY = "orchard cedar harvest"


def audit(call, manager, expected, wait=10):
    # A count alone could substitute another user's interaction for a lost one.
    end = clock() + wait
    pending = dict(expected)
    while pending:
        cursor = {}
        for _ in range(len(expected) // 100 + 20):
            page = call(
                manager, "/v1/reports/audit?" + urlencode(dict(limit=200, **cursor))
            )
            for row in page["entries"]:
                key = row["request_id"]
                if key in pending:
                    require(pending.pop(key) == (row["uid"], row["status"]), "audit")
            if not pending or not page.get("next_before"):
                break
            cursor = {"before": page["next_before"]}
        if pending:
            require(clock() < end, "audit")
            time.sleep(0.1)
    return len(expected)


def refused(fn, status, slug, rule):
    try:
        fn()
    except Problem as e:
        require((e.status, e.slug) == (status, slug), rule)
    else:
        raise Broken(rule)


class Tenant:
    def __init__(self, call, rw, manager, collections, readers, seed):
        self.call = call
        self.rw = rw
        self.manager = manager
        self.cols = collections
        self.readers = readers
        self.seed = seed
        self.sources = {}
        self.counts = Counter()

    def verify(self, hits, env, col):
        require(
            hits
            and env
            and env.get("index_version")
            and type(env.get("event_watermark")) is int,
            "provenance",
        )
        for path in env.get("source_paths", []):
            require(
                path.startswith(col + "/") and path in self.sources,
                "user"
                if path.startswith(self.cols[-1] + "/") and col != self.cols[-1]
                else "tenant",
            )
        for hit in hits:
            path = hit.get("source_path", "")
            require(path.startswith(col + "/") and path in self.sources, "tenant")
            for k in ("chunk_id", "source_id", "source_path", "source_content_hash"):
                require(
                    hit.get(k)
                    and hit[k]
                    in env.get(
                        "source_content_hashes"
                        if k == "source_content_hash"
                        else k + "s",
                        [],
                    ),
                    "provenance",
                )
            require(
                self.sources[path] == (hit["source_id"], hit["source_content_hash"]),
                "provenance",
            )
            n = int(path.split("/")[-1].split(".")[0])
            require(
                hit.get("text")
                and hit["text"].encode() in document(self.seed, n).split(b"\n\n"),
                "provenance",
            )

    def search(self, actor, col, pin=None, query=QUERY, *, timed=False):
        body = {"collection": col, "query": query, "top_k": 4}
        if pin:
            body["index_version"] = pin
        start = clock()
        result = self.call(actor, SEARCH, body)
        elapsed = (clock() - start) * 1000
        env = result.get("envelope", {})
        hits = result.get("hits", [])
        self.verify(hits, env, col)
        if timed:
            return elapsed
        return env["index_version"], [
            (h["chunk_id"], h["source_path"], h["text"]) for h in hits
        ]

    def controls(self, foreign, before):
        public, private = self.cols[0], self.cols[-1]
        reader = self.readers[0]
        self.search(self.rw, private)
        refused(
            lambda: self.call(reader, SEARCH, {"collection": private, "query": QUERY}),
            404,
            "not-found",
            "user",
        )
        refused(
            lambda: self.call(foreign, SEARCH, {"collection": public, "query": QUERY}),
            404,
            "not-found",
            "tenant",
        )
        uid = public + "-revoked"
        grant = self.call(
            self.manager,
            "/v1/access-tokens",
            {"uid": uid, "access_level": 0, "scopes": ["query"]},
        )
        actor = (grant["token"], uid, self.rw[2])
        self.search(actor, public)
        self.call(self.manager, f"/v1/access-tokens/{grant['jti']}/revoke", {})
        refused(
            lambda: self.call(actor, SEARCH, {"collection": public, "query": QUERY}),
            401,
            "token-revoked",
            "revocation",
        )
        require(self.search(reader, public, before[0]) == before, "pin")
        self.history()

    def history(self):
        version = self.call(self.rw, "/v1/versions", {})["version_id"]
        path = f"/v1/versions/{version}"

        def append(key):
            body = {
                "claim_type": "fact",
                "subject": "orchard",
                "key": key,
                "value": "cedar",
            }
            row = self.call(self.rw, path + "/claims", body)["claim"]
            require(
                row.get("provenance")
                in (
                    "witnessed",
                    "backfilled",
                    "repaired",
                    "emergent",
                    "coverage_repair",
                ),
                "claim",
            )
            require(
                row["status"] == "accepted"
                and all(row[k] == v for k, v in body.items()),
                "history",
            )
            return row

        first = append("east")
        second = append("west")
        head = self.call(self.rw, path + "/facts")["facts"]
        old = self.call(self.rw, path + f"/facts?as_of_seq={first['seq']}")["facts"]
        require(
            second["seq"] > first["seq"]
            and first["id"] != second["id"]
            and old == [first]
            and len(head) == 2
            and first in head
            and second in head,
            "history",
        )

    def configure(self, endpoint, *, completion=None, retrieval=None, chunk_chars=256):
        name = self.cols[0]

        def apply(route, kind, spec):
            self.call(
                self.rw,
                "/v1/" + route,
                {
                    "apiVersion": "munarium.ioka.io/v1",
                    "kind": kind,
                    "metadata": {"name": name, "version": 1},
                    "spec": spec,
                },
                yaml=True,
            )

        apply(
            "providers",
            "ProviderConfig",
            {
                "provider": "ollama",
                "endpoint": endpoint,
                "models": {"complete": ["orchard"], "fast": "orchard"},
            },
        )
        apply(
            "shapes",
            "Shape",
            {
                "chunking": {"strategy": "para@1", "max_chars": chunk_chars},
                "indexing": {"rrf_k": 60, "candidate_n": 50},
            },
        )
        apply(
            "runbooks",
            "Runbook",
            {
                "collections": [
                    {
                        "name": c,
                        "shape": name + "@1",
                        "accessLevel": int(c == self.cols[-1]),
                        "sources": {
                            "filenamePrefix": c + "/",
                            "mediaTypes": ["text/plain"],
                        },
                    }
                    for c in self.cols
                ],
                "retrieval": retrieval or {"topK": 4, "candidateN": 50, "rrfK": 60},
                "models": {
                    "tasks": {"completion": {"provider": name, "tier": "fast"}},
                    "allowOverrides": [name],
                },
                "completion": completion
                or {
                    "maxTokens": 256,
                    "contextCharBudget": 12000,
                    "promptTemplate": "Evidence: {context}\nQuestion: {query}",
                },
                "steps": [
                    {"resolveSources": {}},
                    {"buildIndex": {}},
                    {"verify": {}},
                    {"cutover": {"approval": "required"}},
                ],
            },
        )

    def ingest(self, col, n):
        data = document(self.seed, n)
        path = f"{col}/{n}.txt"
        digest = sha(data)
        result = self.call(
            self.rw,
            "/v1/ingest",
            {
                "filename": path,
                "media_type": "text/plain",
                "content_base64": base64.b64encode(data).decode(),
                "sha256": digest,
            },
        )
        require(
            result.get("bound_to") == [col]
            and result.get("sha256") == digest
            and result.get("source_id")
            and not result.get("error"),
            "ingest",
        )
        self.sources[path] = (result["source_id"], digest)
        self.counts[col] += 10

    def build(self, window):
        window.append(clock())
        run = self.call(
            self.rw, f"/v1/runbooks/{self.cols[0]}@1/runs", {}, timeout=3600
        )
        window.append(clock())
        path = "/v1/runs/" + run["run_id"]
        remaining = set(self.cols)
        while remaining:
            state = self.call(self.rw, path)
            steps = state["steps"]
            pending = [s for s in steps if s["state"] == "awaiting_approval"]
            require(
                len(pending) == 1 and state["state"] == "awaiting_approval", "cutover"
            )
            step = pending[0]
            col = step["name"].removeprefix("cutover:")
            require(col in remaining and step["name"] == "cutover:" + col, "cutover")
            require(
                any(
                    s["name"] == "verify:" + col
                    and s["state"] == "done"
                    and s["detail"]["chunks"] == self.counts[col]
                    for s in steps
                ),
                "chunks",
            )
            self.call(
                self.rw, f"{path}/steps/{step['ordinal']}/approve", {}, timeout=3600
            )
            remaining.remove(col)
        require(self.call(self.rw, path)["state"] == "done", "cutover")

    def answer(self, fixture):
        actor = self.readers[0]
        previous = len(fixture.times) if fixture else 0
        session = self.call(actor, f"/v1/runbooks/{self.cols[0]}@1/sessions", {})
        start = clock()
        path = f"/v1/sessions/{session['session_id']}"
        try:
            result = self.call(
                actor, path + "/turns", {"query": QUERY, "complete": True}
            )
            elapsed = (clock() - start) * 1000
        finally:
            self.call(actor, path + "/close", {})
        allowed = set(self.cols[:-1])
        require(
            set(result["collections_searched"]) == allowed and not result["skipped"],
            "user",
        )
        envs = {e["collection"]: e["envelope"] for e in result["envelopes"]}
        require(set(envs) == allowed and result["hits"], "provenance")
        for hit in result["hits"]:
            col = hit["collection"]
            require(col in allowed, "user")
            self.verify([hit], envs[col], col)
        reply = result["completion"]
        require(
            len(fixture.times) == previous + 1
            and reply["text"] == fixture.answer
            and reply["model"] == "orchard",
            "answer",
        )
        return {
            "round_trip_ms": elapsed,
            "fixture_ms": fixture.times[-1],
            "server_and_transport_ms": elapsed - fixture.times[-1],
            "model": "orchard",
        }


@contextlib.contextmanager
def stand_in():
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            start = clock()
            size = int(self.headers.get("Content-Length", 0))
            if self.path != "/api/chat" or not 0 < size < 1000000:
                self.send_error(400)
                return
            request = json.loads(self.rfile.read(size))
            self.server.prompt_sizes.append(
                sum(len(m["content"]) for m in request.get("messages", []))
            )
            raw = canonical(
                {
                    "model": request["model"],
                    "done": True,
                    "done_reason": "stop",
                    "message": {"role": "assistant", "content": self.server.answer},
                    "prompt_eval_count": 100,
                    "eval_count": 4,
                }
            )
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.server.times.append((clock() - start) * 1000)
            self.wfile.write(raw)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.answer = "Cedar " + secrets.token_hex(8)
        server.times = []
        server.prompt_sizes = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def connect(origin, timeout):
    # Direct connection. Never use a proxy, follow redirects or copy credentials to ops.
    cls = (
        http.client.HTTPSConnection
        if origin.scheme == "https"
        else http.client.HTTPConnection
    )
    return cls(origin.hostname, origin.port, timeout=timeout)


def metric_lines(origin, *, optional=False):
    with contextlib.closing(connect(origin, 10)) as conn:
        conn.request("GET", "/metrics")
        response = conn.getresponse()
        if optional and response.status == 404:
            return []
        require(response.status == 200, "metrics")
        return response.read().decode().splitlines()


# Only these exact series may enter a receipt. In particular, keep arbitrary
# labels out even when an older or unrelated exporter uses a familiar prefix.
SERIES = {
    "server": {
        "munarium_db_pool_requests_total": "explicit pool checkout attempts",
        "munarium_db_pool_waits_total": "explicit pool waits",
        "munarium_db_pool_wait_seconds_total": "explicit pool checkout wait",
        "munarium_direct_build_memory_waits_total": "direct build memory wait count",
        "munarium_direct_build_memory_wait_seconds_total": "direct build memory wait",
        **{
            f'munarium_admission_{field}_total{{queue="{queue}"}}': f"{queue} admission {signal}"
            for field, signal in (
                ("requests", "attempts"),
                ("waits", "wait count"),
                ("wait_seconds", "wait"),
            )
            for queue in ("evidence", "inference")
        },
        **{
            f'munarium_cache_entries{{cache="{cache}"}}': f"{cache} cache entry count"
            for cache in ("l0", "l1", "evidence", "embedding")
        },
        **{
            f'munarium_cache_bytes{{cache="{cache}"}}': f"{cache} cache payload bytes"
            for cache in ("l0", "l1", "evidence")
        },
    },
    "lens": {
        f'munarium_lens_{field}_total{{stage="reranking"}}': signal
        for field, signal in (
            ("admission_requests", "admission attempts"),
            ("admission_waits", "wait count"),
            ("admission_expired", "expiry"),
            ("admission_wait_seconds", "admission wait"),
            ("execution_seconds", "execution time"),
            ("execution_batches", "batch count"),
            ("execution_items", "batch items"),
            ("execution_tokens", "batch tokens"),
        )
    },
    "matrix": {
        "munarium_matrix_source_throttles_total": "connector throttle count",
        'munarium_matrix_source_lag_seconds{kind="document"}': "document modification age",
        **{
            f'munarium_matrix_source_pass_bytes{{kind="{kind}"}}': f"{kind} pass bytes"
            for kind in ("dynamodb", "cosmos", "document")
        },
    },
}


def signals(product, lines):
    samples = {}
    for line in lines:
        key, _, raw = line.partition(" ")
        if key not in SERIES[product]:
            continue
        require(key not in samples, "metrics")
        try:
            value = float(raw) if "_seconds" in key else int(raw)
        except ValueError:
            raise Broken("metrics") from None
        require(0 <= value < math.inf, "metrics")
        samples[key] = value
    return samples


def component_signals(origin, product):
    return signals(product, metric_lines(origin, optional=True))


def counters(origin):
    lines = metric_lines(origin)
    require(any(s.startswith("munarium_build_info{") for s in lines), "metrics")
    totals = {"signals": signals("server", lines)}
    for name in (
        "interactions_dropped_total",
        "interactions_insert_failures_total",
        "interactions_queue_depth",
        "load_shed_total",
        "admission_shed_total",
    ):
        values = [
            int(line.rsplit(" ", 1)[1])
            for line in lines
            if line.startswith(("munarium_" + name + " ", "munarium_" + name + "{"))
        ]
        require(values or name != "interactions_queue_depth", "metrics")
        totals[name] = sum(values)
    return totals


def check_loss(before, after):
    for name in ("interactions_dropped_total", "interactions_insert_failures_total"):
        require(before[name] == after[name], "audit")


def problem_slug(status, data, content_type):
    prefix = "https://munarium.ioka.io/problems/"
    uri = data.get("type", "")
    if (
        content_type == "application/problem+json"
        and data.get("status") == status
        and isinstance(uri, str)
        and uri.startswith(prefix)
    ):
        return uri[len(prefix) :]
    return ""


class Client:
    def __init__(self, origin, credentials):
        self.origin = origin
        self.pending = [{} for _ in credentials]
        self.lock = threading.Lock()
        self.checked = 0
        self.early = Counter()
        self.local = threading.local()
        self.connections = []

    def close(self):
        for conn in self.connections:
            conn.close()

    def call(self, actor, path, body=None, *, yaml=False, timeout=30, method=None):
        token, uid, idx = actor
        headers = {
            "Authorization": "Bearer " + token,
            "X-Munarium-Uid": uid,
            "Content-Type": "text/yaml" if yaml else "application/json",
        }
        if body is not None and path.startswith("/v1/versions"):
            headers["Idempotency-Key"] = secrets.token_hex(16)
        conn = getattr(self.local, "conn", None)
        if conn is None:
            self.local.conn = conn = connect(self.origin, timeout)
            with self.lock:
                self.connections.append(conn)
        conn.timeout = timeout
        if conn.sock:
            conn.sock.settimeout(timeout)
        try:
            conn.request(
                method or ("GET" if body is None else "POST"),
                path,
                None if body is None else canonical(body),
                headers,
            )
            response = conn.getresponse()
            status = response.status
            record = response.getheader("x-munarium-request-id")
            data = json.loads(response.read() or b"{}")
        except Exception:
            conn.close()
            raise
        if status >= 300:
            slug = problem_slug(status, data, response.headers.get_content_type())
            # These exact middleware refusals precede interaction capture.
            if not record and (
                (status, slug) == (503, "overloaded")
                or (status, slug, path) == (401, "token-revoked", SEARCH)
                or (status, slug, data.get("quota"))
                == (429, "quota-exceeded", "requests_per_minute")
            ):
                with self.lock:
                    self.early[slug] += 1
                raise Problem(status, slug)
        if path.startswith("/v1") and not path.startswith("/v1/reports/audit"):
            with self.lock:
                require(record and record not in self.pending[idx], "audit")
                self.pending[idx][record] = (uid, status)
        if status >= 300:
            if path == SEARCH and (status, slug) == (429, "quota-exceeded"):
                require(data.get("quota") == "requests_per_minute", "quota kind")
            raise Problem(status, slug, data.get("detail", ""))
        return data

    def drain(self, manager):
        expected = self.pending[manager[2]]
        self.checked += audit(self.call, manager, expected)
        expected.clear()


def grade(case, data):
    goals = case["objectives"]
    outcomes = dict.fromkeys(goals, "not measured")
    if not goals:
        return outcomes

    def compare(key, value):
        if value is not None:
            outcomes[key] = "met" if value <= goals[key] else "missed"

    if data.get("failure") in (
        "audit",
        "tenant",
        "user",
        "pin",
        "revocation",
        "history",
        "claim",
        "provenance",
    ):
        outcomes["failed_assertions"] = "missed"
        if data["failure"] == "audit":
            outcomes["lost_audit"] = "missed"
    if data["state"] != "complete":
        return outcomes
    compare("lost_audit", 0)
    compare("failed_assertions", 0)
    if any(r["outcome"] == "not_started" for r in data["raw"]):
        return outcomes
    stats = summary([r for r in data["raw"] if r["phase"] == "mixed"])
    for key in ("p95_ms", "p99_ms"):
        compare(key, stats[key])
    compare("freshness_ms", data.get("freshness_ms"))
    ratios = data.get("neighbor_ratios", [])
    if ratios and (
        None not in ratios or any(v and v > goals["neighbor_ratio"] for v in ratios)
    ):
        compare("neighbor_ratio", max(v for v in ratios if v is not None))
    total = summary(data["raw"])
    if total["started"]:
        compare(
            "error_per_mille",
            1000 * sum(total[k] for k in ERRORS) / total["started"],
        )
    if any(r.get("status") == 503 and r["outcome"] != "refused" for r in data["raw"]):
        outcomes["typed_overload"] = "missed"
    elif total["refused"]:
        outcomes["typed_overload"] = "met"
    return outcomes


def gaps(data=None):
    """Drop only the individual observations actually present on a scrape."""
    data = data or {}
    missing = []

    def gap(interface, signal, change):
        missing.append(
            {"interface": interface, "signal": signal, "smallest_change": change}
        )

    gap(
        "Server audit report",
        "interactions for early quota, revoked search and overload refusals",
        "Assign request IDs and record these pre-capture responses.",
    )
    gap(
        "Server metrics",
        "database I/O and lock wait",
        "Sample database wait statistics.",
    )
    gap(
        "Server metrics",
        "implicit database checkouts",
        "Expose wait time inside SQLx query execution.",
    )
    gap(
        "Server metrics",
        "hydration, staging and retained bytes",
        "Time hydration and report store sizes.",
    )
    gap(
        "Retrieval fixture",
        "recall, cold OS and PostgreSQL caches",
        "Supply relevance labels and independent cache residency evidence.",
    )
    gap(
        "Matrix sync reports",
        "source lag",
        "Compare a source head with the consumed position.",
    )
    gap(
        "Matrix sync reports",
        "connection pressure and coverage fraction",
        "Report connection waits and snapshot extent per pass.",
    )
    gap(
        "Lens metrics",
        "stage queue depth, tokenization and model load time",
        "Report queue length and time tokenization and loading separately.",
    )
    gap(
        "Lens metrics",
        "process and device memory, device utilization",
        "Sample resource use.",
    )

    def check(product, *snapshots):
        # Share presence, never values, across process lifetimes. An exact
        # label match matters even for two gauges in the same family.
        seen = {
            key
            for snapshot in snapshots
            if isinstance(snapshot, dict)
            for key, value in snapshot.get("signals", {}).items()
            if value is not None
        }
        for key, signal in SERIES[product].items():
            if key not in seen:
                gap(
                    product.title() + " metrics",
                    signal,
                    f"Measure the corresponding workload and expose {key}.",
                )

    restart = data.get("restart", {})
    check(
        "server",
        data.get("counters_before"),
        data.get("counters_after"),
        data.get("before_cold_stop"),
        data.get("cold_counters"),
        restart.get("before_stop"),
        restart.get("after_start"),
        data.get("final_counters"),
    )
    check("matrix", data.get("matrix"))
    check("lens", data.get("lens"))
    return missing


STATEMENT = "this run is not a capacity result"


def temperatures(data):
    evidence = data["temperature"]
    require(evidence["previous_pid"] != evidence["pid"], "cold process")
    require(
        len(evidence["cold"]) == len(evidence["warm"]) == data["workload"]["tenants"]
        and all(
            type(ms) in (int, float) and math.isfinite(ms) and ms >= 0
            for ms in evidence["cold"] + evidence["warm"]
        ),
        "paired searches",
    )
    for name in ("cold", "warm"):
        data["phases"][name] = summary(
            [{"ms": ms, "outcome": "completed"} for ms in evidence[name]]
        )
    data["not_run"].remove("cold and warm comparison")


def record(path, case, args, *, runner=None):
    data = {
        "schema": 1,
        "capacity_number": None,
        "capacity_statement": STATEMENT,
        "unmeasured": gaps(),
        "not_run": ["Matrix", "Lens", "cold and warm comparison", "restart", "quota"],
        "workload": case,
        "workload_sha256": sha(canonical(case)),
        "file_sha256": sha(FILE.read_bytes().replace(b"\r\n", b"\n")),
        "state": "running",
        "matrix": "not measured",
        "raw": [],
        "phases": {},
        "checks": {},
        "objectives": {},
        "started_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    data["planned_retrievals"] = (case["tenants"] - 1 + 2 * case["rps"]) * case[
        "seconds"
    ]
    with path.open("xb") as output:
        output.write(canonical(data))
        output.flush()
        try:
            (runner or execute)(case, args, data)
            if "temperature" in data:
                temperatures(data)
            if data.get("procedure") == "local suite":
                require(not data["not_run"], "missing phase")
            require(
                data.get("capacity_number", False) is None
                and data.get("capacity_statement") == STATEMENT
                and all(gap in data["unmeasured"] for gap in gaps(data)),
                "measurement limits",
            )
            data["unmeasured"] = gaps(data)
            data["state"] = "complete"
        except KeyboardInterrupt:
            data["state"] = "interrupted"
        except Broken as e:
            data.update(state="failed", failure=str(e))
        except Problem as e:
            data.update(state="failed", failure="http", status=e.status)
        except (
            OSError,
            http.client.HTTPException,
            ValueError,
            KeyError,
            TypeError,
            IndexError,
            RuntimeError,
        ) as e:
            data.update(state="failed", failure=type(e).__name__)
        data["summary"] = summary(data["raw"])
        data["unoffered"] = data["planned_retrievals"] - len(data["raw"])
        data["objectives"] = grade(case, data)
        if "missed" in data["objectives"].values():
            data["state"] = "failed"
        if data["state"] == "complete":
            if data["summary"]["not_started"]:
                data["state"] = "incomplete"
            if not case["objectives"] and any(data["summary"][k] for k in ERRORS):
                data["state"] = "failed"
        data["raw_sha256"] = sha(canonical(data["raw"]))
        data["id"] = sha(canonical(data))
        output.seek(0)
        output.write(canonical(data) + b"\n")
        output.truncate()
    return {"complete": 0, "failed": 1}.get(data["state"], 3)


def user_counts(case):
    count = case["tenants"]
    base, extra = divmod(case["users"], count)
    return [base + int(i < extra) for i in range(count)]


def setup(case, credentials, client, fixture, data):
    tenants = []
    prefix = "orchard" + secrets.token_hex(6)
    data.update(prefix=prefix, settings=[], loaded=0, verified_chunks=0)
    count = case["tenants"]
    for i, pair in enumerate(credentials):
        rw = (pair["rw"], prefix + "-writer", i)
        manager = (pair["mgmt"], prefix + "-manager", i)
        if i >= count:
            break
        ncols = 2 if i else case["collections"] - 2 * (count - 1)
        cols = [f"{prefix}t{i}c{j}" for j in range(ncols)]
        tenant = Tenant(client.call, rw, manager, cols, [], case["seed"])
        limits = client.call(rw, "/v1/limits")["limits"]
        scale = client.call(manager, "/v1/reports/scale")
        require(limits and scale["db_pool"] and scale["replica_count"] == 1, "settings")
        data["settings"].append(
            {
                "limits": {r["name"]: r["value"] for r in limits},
                "max_connections": scale["db_pool"]["max_connections"],
                "replicas": scale["replica_count"],
                "admission": [
                    {k: r[k] for k in ("plane", "pool", "capacity")}
                    for r in scale["admission"]
                ],
            }
        )
        tenant.configure(f"http://127.0.0.1:{fixture.server_port}")
        tenants.append(tenant)

    # Assign each ordinal once. The additional freshness document goes to the busy tenant.
    placement = [(t, c) for t in tenants for c in t.cols]
    manifest = hashlib.sha256()
    start = clock()
    for n in range(case["documents"]):
        t, col = placement[n % len(placement)]
        t.ingest(col, n)
        manifest.update(
            canonical([n, n % len(placement), sha(document(case["seed"], n))]) + b"\n"
        )
        data["loaded"] += 1
        if len(client.pending[t.rw[2]]) >= 500:
            client.drain(t.manager)
    data["load_ms"] = (clock() - start) * 1000
    data["dataset_sha256"] = manifest.hexdigest()
    start = clock()
    for t in tenants:
        t.build([])
        data["verified_chunks"] += sum(t.counts.values())
    data["build_ms"] = (clock() - start) * 1000
    require(data["verified_chunks"] == case["chunks"], "chunks")
    data["users_per_tenant"] = user_counts(case)
    for t, size in zip(tenants, data["users_per_tenant"]):
        for n in range(size):
            uid = f"{t.cols[0]}u{n}"
            grant = client.call(
                t.manager,
                "/v1/access-tokens",
                {"uid": uid, "access_level": 0, "scopes": ["query"], "ttl_secs": 3600},
            )
            t.readers.append((grant["token"], uid, t.rw[2]))
    return tenants


def scenarios(case, tenants, foreign, fixture, data):
    busy = tenants[0]
    quiet = list(range(1, len(tenants)))
    rate = case["rps"]
    mix = quiet + [0] * (rate - len(quiet))
    rows = data["raw"]

    def phase(name, seq, hz):
        start = len(rows)

        def query(index, i):
            t = tenants[index]
            cycle = i // len(seq)
            pos = cycle * seq.count(index) + seq[: i % len(seq)].count(index)
            return t.search(
                t.readers[pos % len(t.readers)],
                t.cols[pos % (len(t.cols) - 1)],
                timed=True,
            )

        elapsed = offer(rows, name, seq, hz, case["seconds"], query)
        batch = rows[start:]
        stats = summary(batch)
        data["phases"][name] = dict(
            stats, seconds=elapsed, goodput_per_second=stats["completed"] / elapsed
        )
        for r in batch:
            if "rule" in r:
                raise Broken(r["rule"])
        require(stats["completed"] > 0, "no completed retrievals")
        return batch

    data["stage"] = "solo"
    solo = [summary(phase(f"alone-{i}", [i], 1))["p95_ms"] for i in quiet]
    data["stage"] = "rebuild"
    public = busy.cols[0]
    before = busy.search(busy.readers[0], public)
    data["old_index"] = before[0]
    n = case["documents"]
    start = clock()
    busy.ingest(public, n)
    data["addition_sha256"] = sha(document(case["seed"], n))
    window = []

    def refresh():
        busy.build(window)
        current, passages = busy.search(
            busy.readers[0], public, query=sha(f"{case['seed']}/{n}/0".encode())
        )
        require(
            current != before[0]
            and any(p == f"{public}/{n}.txt" for _, p, _ in passages),
            "freshness",
        )
        data.update(active_index=current, freshness_ms=(clock() - start) * 1000)

    with ThreadPoolExecutor(max_workers=1) as worker:
        build = worker.submit(refresh)
        batch = phase("rebuild", [0], rate)
        build.result()
    data["overlap"] = sum(
        1
        for r in batch
        if r["outcome"] == "completed"
        and r["start"] < window[1]
        and r["start"] + r["ms"] / 1000 > window[0]
    )
    data["build_request_ms"] = (window[1] - window[0]) * 1000
    require(data["overlap"], "build overlap")
    data["stage"] = "mixed"
    with ThreadPoolExecutor(max_workers=1) as worker:
        checks = worker.submit(busy.controls, foreign, before)
        mixed = phase("mixed", mix, rate)
        checks.result()
    data["checks"].update(
        dict.fromkeys(["pin", "history", "revocation", "user", "tenant"], "passed")
    )
    data["revocation_check"] = True
    data["solo_p95_ms"] = solo
    data["adjacent_p95_ms"] = []
    data["neighbor_ratios"] = []
    for i, baseline in zip(quiet, solo):
        adjacent = summary([r for r in mixed if r["tenant"] == i])["p95_ms"]
        data["adjacent_p95_ms"].append(adjacent)
        data["neighbor_ratios"].append(
            adjacent / baseline if adjacent is not None and baseline else None
        )
    data["stage"] = "answer"
    data["answer"] = busy.answer(fixture)
    data["checks"]["provenance"] = "passed"


def execute(case, args, data, *, credentials=None, extra=None):
    data["stage"] = "inputs"
    creds = (
        credentials
        if credentials is not None
        else json.loads(
            args.credentials.read_bytes()
            if args.credentials
            else os.environ["CAPACITY_CREDENTIALS"],
            object_pairs_hook=unique,
        )
    )
    require(
        isinstance(creds, list) and len(creds) == max(2, case["tenants"]), "credentials"
    )
    for pair in creds:
        keys(pair, ("rw", "mgmt"))
        require(all(isinstance(v, str) and v for v in pair.values()), "credentials")
    require(len({p["rw"] for p in creds}) == len(creds), "credentials")
    client = Client(target(args.target, args.allow_host), creds)
    data["pre_capture_refusals"] = client.early
    ops = target(args.ops, args.allow_host)
    data.update(
        server_sha256=args.server_sha256,
        cache=args.cache,
        cpus=args.cpus,
        memory_mib=args.memory_mib,
        postgres=args.postgres,
        driver_os=platform.system(),
        python=platform.python_version(),
        server_version=client.call((creds[0]["rw"], "capacity", 0), "/version")[
            "version"
        ],
        counters_before=counters(ops),
        stage="setup",
    )
    with contextlib.closing(client), stand_in() as fixture:
        tenants = setup(case, creds, client, fixture, data)
        foreign = (creds[1]["rw"], data["prefix"] + "-other", 1)
        scenarios(case, tenants, foreign, fixture, data)
        data["stage"] = "audit"
        for i, pair in enumerate(creds):
            client.drain((pair["mgmt"], "observer", i))
        data["audited"] = client.checked
        data["counters_after"] = counters(ops)
        check_loss(data["counters_before"], data["counters_after"])
        if extra:
            extra(client, tenants, fixture)
            data["audited"] = client.checked
        data["checks"]["audit"] = "passed"
        data["stage"] = "done"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=NAMES)
    parser.add_argument("--target", required=True)
    parser.add_argument("--ops", required=True)
    parser.add_argument("--allow-host")
    parser.add_argument("--credentials", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--cache", choices=("cold", "warm"), required=True)
    parser.add_argument("--server-sha256", required=True)
    parser.add_argument("--cpus", type=int, required=True)
    parser.add_argument("--memory-mib", type=int, required=True)
    parser.add_argument("--postgres", type=int, required=True)
    args = parser.parse_args()
    if (
        not re.fullmatch("[a-f0-9]{64}", args.server_sha256)
        or min(args.cpus, args.memory_mib, args.postgres) < 1
    ):
        parser.error("invalid build or hardware identity")
    try:
        return record(args.output, load(args.name), args)
    except (ValueError, OSError):
        parser.error("invalid workload or output unavailable")


if __name__ == "__main__":
    raise SystemExit(main())
