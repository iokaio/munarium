# SPDX-License-Identifier: Apache-2.0
"""Run the capacity procedure with disposable local Server, Matrix and Lens processes."""

import argparse
import contextlib
import hashlib
import http.client
import json
import os
import re
import secrets
import socket
import subprocess
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from time import monotonic as clock
from urllib.parse import urlsplit

import capacity as cap
import capacity_limits as limits
from capacity import Broken, require


def database(name):
    url = os.environ[name]
    parsed = urlsplit(url)
    require(
        parsed.scheme in ("postgres", "postgresql")
        and parsed.hostname == "127.0.0.1"
        and parsed.port
        and parsed.port != 11434
        and re.fullmatch("/[a-zA-Z0-9_]+", parsed.path)
        and not parsed.query
        and not parsed.fragment,
        "local database",
    )
    return url


def address():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return "127.0.0.1:" + str(sock.getsockname()[1])


def request(origin, path, body=None, token=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
        headers["X-Munarium-Uid"] = "orchard"
    with contextlib.closing(cap.connect(origin, 10)) as conn:
        conn.request(
            "GET" if body is None else "POST",
            path,
            None if body is None else cap.canonical(body),
            headers,
        )
        reply = conn.getresponse()
        raw = reply.read()
        if reply.status != 200:
            raise cap.Problem(reply.status, "")
        return json.loads(raw, object_pairs_hook=cap.unique)


class Process:
    """Only ever stop a child created here. Keep old environments and logs out."""

    def __init__(self, executable, root, config):
        self.exe = executable.resolve(strict=True)
        self.root = root
        self.env = {
            key: os.environ[key]
            for key in ("SystemRoot", "WINDIR", "PATH", "TEMP", "TMP", "TMPDIR")
            if key in os.environ
        }
        self.env.update(config)
        self.child = None
        with self.exe.open("rb") as stream:
            digest = hashlib.sha256()
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(block)
        self.digest = digest.hexdigest()

    def start(self, origin):
        require(self.child is None, "child already running")
        self.child = subprocess.Popen(
            [str(self.exe)],
            cwd=self.root,
            env=self.env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        end = clock() + 60
        while clock() < end:
            require(self.child.poll() is None, "child exited")
            try:
                with contextlib.closing(cap.connect(origin, 2)) as conn:
                    conn.request("GET", "/readyz")
                    reply = conn.getresponse()
                    reply.read()
                    if reply.status == 200 and self.child.poll() is None:
                        return self.child.pid
            except (OSError, http.client.HTTPException):
                pass
            time.sleep(0.05)
        raise Broken("readiness")

    def close(self):
        if self.child is not None:
            if self.child.poll() is None:
                self.child.terminate()
                try:
                    self.child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    self.child.kill()
                    self.child.wait()
            self.child = None


def credentials():
    return {role: secrets.token_hex(24) for role in ("rw", "mgmt")}


def static_tokens(pairs, prefix):
    return ",".join(
        f"{token}:{prefix}{i}:{role}"
        for i, pair in enumerate(pairs)
        for role, token in pair.items()
    )


def compare_search(tenant, expected):
    result = tenant.search(tenant.readers[0], tenant.cols[0])
    require(result == expected, "changed result")


def references(tenants):
    return [t.search(t.readers[0], t.cols[0]) for t in tenants]


def check_quota(rows, neighbors):
    busy = [r for r in rows if r["tenant"] == 0]
    require(busy and all(r["outcome"] == "quota_refused" for r in busy), "busy quota")
    results = []
    for i in range(1, neighbors + 1):
        group = [r for r in rows if r["tenant"] == i]
        require(group and all(r["outcome"] == "completed" for r in group), "neighbor")
        results.append(cap.summary(group))
    return results


def quota(case, tenants, data):
    data["stage"] = "quota"
    busy = tenants[0]
    expected = references(tenants)
    current = busy.call(busy.manager, "/v1/quotas")
    name = "requests_per_minute"
    require(current["quota"] == name and current["value"] is None, "existing quota")
    change = {"quota": name, "revision": current["revision"], "value": 0}
    applied = busy.call(busy.manager, "/v1/quotas", change, method="PUT")
    rows = []
    data["quota"] = {"value": 0, "raw": rows, "quota": name}
    try:
        require(
            applied["value"] == 0 and applied["revision"] == current["revision"] + 1,
            "set quota",
        )
        sequence = list(range(1, len(tenants))) + [0] * (case["rps"] - len(tenants) + 1)

        def search(i, _):
            compare_search(tenants[i], expected[i])

        elapsed = cap.offer(
            rows, "quota", sequence, case["rps"], case["seconds"], search
        )
        data["phases"]["quota"] = dict(cap.summary(rows), seconds=elapsed)
        data["quota"]["neighbors"] = check_quota(rows, len(tenants) - 1)
        if len(tenants) == 1:
            data["quota"]["comparison"] = "not measured on the single-tenant workload"
    finally:
        clear = {"quota": name, "revision": applied["revision"], "clear": True}
        restored = busy.call(busy.manager, "/v1/quotas", clear, method="PUT")
        require(
            restored["value"] is None
            and restored["revision"] == applied["revision"] + 1,
            "clear quota",
        )
    compare_search(busy, expected[0])
    data["checks"]["quota"] = "passed"


def check_window(rows, stopped, ready, *, launching=None):
    if launching is None:
        launching = ready
    require(
        all(
            row["outcome"] in ("completed", "connection_error", "refused")
            for row in rows
        ),
        "restart outcome",
    )
    require(
        all(r["op"] == "write" or r.get("slug") != "head-conflict" for r in rows),
        "read conflict",
    )
    for op in ("write", "read"):
        group = [row for row in rows if row["op"] == op]
        good = [row for row in group if row["outcome"] == "completed"]
        # A TCP attempt can begin while stopped but connect to the new child.
        down = [
            r
            for r in group
            if stopped <= r["start"] and r["start"] + r["ms"] / 1000 < launching
        ]
        require(
            any(r["start"] + r["ms"] / 1000 <= stopped for r in good)
            and down
            and all(r["outcome"] == "connection_error" for r in down)
            and any(r["start"] >= ready for r in good),
            "restart overlap",
        )


def check_written(accepted, facts):
    require(
        accepted
        and len({r["id"] for r in accepted}) == len(accepted)
        and all(facts.count(row) == 1 for row in accepted),
        "durability",
    )


def observe(info, read):
    """One reconnect for a verification GET. Offered operations never use this."""
    try:
        return read()
    except ConnectionResetError:
        info["observation_resets"] = info.get("observation_resets", 0) + 1
        return read()


def restart(server, client, ops, tenant, data):
    data["stage"] = "restart"
    version = client.call(tenant.rw, "/v1/versions", {})["version_id"]
    path = f"/v1/versions/{version}"
    expected = references([tenant])[0]
    accepted = []
    rows = []
    result = data["restart"] = {"raw": rows, "previous_pid": server.child.pid}
    start = threading.Event()

    def send(_, i):
        start.set()
        if i % 2:
            compare_search(tenant, expected)
            return
        body = {
            "claim_type": "fact",
            "subject": "orchard",
            "key": f"row{i}",
            "value": "cedar",
        }
        claim = client.call(tenant.rw, path + "/claims", body)["claim"]
        require(
            claim["status"] == "accepted"
            and all(claim[k] == v for k, v in body.items()),
            "claim",
        )
        accepted.append(claim)

    def replace():
        require(start.wait(10), "restart schedule")
        time.sleep(1.1)
        result["before_stop"] = observe(result, lambda: cap.counters(ops))
        cap.check_loss(data["cold_counters"], result["before_stop"])
        server.close()
        result["stopped"] = clock()
        # Cover both read and write deadlines even on systems with TCP retries.
        time.sleep(3.25)
        result["launching"] = clock()
        result["pid"] = server.start(ops)
        result["ready"] = clock()
        result["after_start"] = observe(result, lambda: cap.counters(ops))
        cap.check_loss(dict.fromkeys(result["after_start"], 0), result["after_start"])

    # An independent replacement thread never reschedules offers or retries a write.
    with ThreadPoolExecutor(max_workers=1) as pool:
        replacing = pool.submit(replace)
        elapsed = cap.offer(rows, "restart", [0], 4, 8, send)
        replacing.result()
    for i, row in enumerate(rows):
        row["op"] = "read" if i % 2 else "write"
    result["accepted"] = len(accepted)
    data["phases"]["restart"] = dict(cap.summary(rows), seconds=elapsed)
    require(result["pid"] != result["previous_pid"], "restart process")
    # Close the coordinator thread's pre-restart keepalive before verification.
    client.close()
    facts = observe(result, lambda: client.call(tenant.rw, path + "/facts"))["facts"]
    check_written(accepted, facts)
    result["verified"] = len(accepted)
    result["accepted_sha256"] = cap.sha(
        cap.canonical(sorted(accepted, key=lambda r: r["seq"]))
    )
    result["unacknowledged_in_history"] = len(facts) - len(accepted)
    compare_search(tenant, expected)
    check_window(
        rows, result["stopped"], result["ready"], launching=result["launching"]
    )
    data["checks"]["restart"] = "passed"


MODEL = "lens-reference/rerank-v1"


def check_lens(ready):
    stages = ready["stages"]
    require(
        ready["status"] == "ready"
        and len(stages) == 1
        and stages[0]["stage"] == "reranking"
        and stages[0]["backend"] == "reference"
        and stages[0]["model"] == MODEL
        and stages[0]["retrieval_model"] is False,
        "reference model",
    )


def rerank(origin, submitted):
    body = {"model": MODEL, "query": "cedar", "documents": ["apple pear", "cedar"]}
    began = clock()
    result = request(origin, "/v1/rerank", body)
    end = clock()
    require(
        result["model"] == MODEL
        and result["usage"]["total_tokens"] == 5
        and result["results"]
        == [
            {"index": 1, "relevance_score": 1.0},
            {"index": 0, "relevance_score": 0.0},
        ],
        "rerank",
    )
    return {
        "driver_queue_ms": (began - submitted) * 1000,
        "service_ms": (end - began) * 1000,
    }


def queue_age(rows):
    queued = [r for r in rows if r["queue"] == "sync" and r["state"] == "queued"]
    if not queued:
        return None
    age = queued[0]["oldest_age_seconds"]
    require(
        len(queued) == 1 and queued[0]["count"] > 0 and type(age) is int and age >= 0,
        "queue age",
    )
    return age


def check_jobs(accepted, refused, jobs, runs, refusals):
    by_id = {r["id"]: r for r in runs}
    require(
        len(jobs) == len(accepted) == len(runs) == len(by_id)
        and set(accepted) == {j["id"] for j in jobs}
        and refused in accepted
        and len(accepted) > 1
        and {j.get("run_id") for j in jobs} == set(by_id),
        "matrix coverage",
    )
    for job in jobs:
        source = accepted[job["id"]]
        run = by_id[job["run_id"]]
        require(
            job["kind"] == job["queue"] == "sync"
            and job["target"] == run["source"] == source,
            "matrix attribution",
        )
        if job["id"] == refused:
            require(
                job["state"] == "failed"
                and job.get("error_code") == "source_unavailable"
                and run["state"] == "refused"
                and run.get("refusal"),
                "matrix refusal",
            )
        else:
            require(
                job["state"] == "done"
                and not job.get("error_code")
                and run["state"] == "ok"
                and not run.get("refusal")
                and run["records_read"] == run["documents_uploaded"] == 1,
                "matrix completion",
            )
    require(
        refusals == [{"kind": "sync", "code": "source_unavailable", "count": 1}],
        "matrix refusals",
    )


def asset(table, endpoint):
    return {
        "apiVersion": "munarium.ioka.io/v1",
        "kind": "DataSource",
        "metadata": {"name": table, "version": 1},
        "spec": {
            "adapter": "dynamodb",
            "connection": {
                "region": "us-east-1",
                "emulatorEndpoint": endpoint,
                "consistentRead": True,
                "attributes": [
                    {
                        "kind": "S",
                        "column": {
                            "id": "item",
                            "name": "item",
                            "type": "string",
                            "nullable": False,
                        },
                    }
                ],
            },
            "egress": {"allowHosts": ["127.0.0.1"], "allowPrivateRanges": True},
            "role": {"mustBe": {"readOnly": False, "notOwner": False}},
            "sync": {
                "mode": "snapshot",
                "deletes": {"kind": "unsupported"},
                "entity": {"table": table, "key": ["item"]},
                "projection": ["item"],
            },
        },
    }


@contextlib.contextmanager
def source(tables):
    """The first job exhausts Matrix's four Scan attempts. Subsequent jobs read one row."""
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length < 65536:
                self.send_error(400)
                return
            table = json.loads(self.rfile.read(length))["TableName"]
            operation = self.headers.get("X-Amz-Target")
            status = 200
            if table not in tables:
                self.send_error(400)
                return
            if operation == "DynamoDB_20120810.DescribeTable":
                reply = {
                    "Table": {
                        "TableName": table,
                        "TableStatus": "ACTIVE",
                        "TableId": table,
                        "CreationDateTime": 1730000000.0,
                        "KeySchema": [{"AttributeName": "item", "KeyType": "HASH"}],
                        "AttributeDefinitions": [
                            {"AttributeName": "item", "AttributeType": "S"}
                        ],
                    }
                }
            elif operation == "DynamoDB_20120810.Scan":
                if self.server.throttles < 4:
                    reply = {
                        "__type": "ThrottlingException",
                        "message": "fictional orchard limit",
                    }
                    status = 400
                else:
                    reply = {
                        "Items": [{"item": {"S": table}}],
                        "Count": 1,
                        "ScannedCount": 1,
                    }
            else:
                self.send_error(400)
                return
            raw = cap.canonical(reply)
            self.send_response(status)
            self.send_header("Content-Type", "application/x-amz-json-1.0")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
            if status == 400:
                self.server.throttles += 1
            elif operation == "DynamoDB_20120810.Scan":
                self.server.last_scan_bytes = len(raw)
                self.server.scans.append(table)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as httpd:
        httpd.throttles = 0
        httpd.scans = []
        httpd.last_scan_bytes = None
        worker = threading.Thread(target=httpd.serve_forever, daemon=True)
        worker.start()
        try:
            yield httpd
        finally:
            httpd.shutdown()
            worker.join()


def matrix_load(origin, tokens, tables, fixture, info):
    def report(path):
        return request(origin, "/v1/" + path, token=tokens["mgmt"])

    accepted = {}
    info["kind"] = "sync"
    info["accepted"] = accepted
    # The extra first pass must refuse. Reuse its source for the successful pass.
    for name in [tables[0], *tables]:
        reply = request(origin, f"/v1/datasources/{name}/sync", {}, tokens["rw"])
        ids = reply["jobs"]
        require(
            reply["accepted"] == len(ids) == 1 and ids[0] not in accepted, "enqueue"
        )
        accepted[ids[0]] = name
    ages = info["queued_age_seconds"] = []
    deadline = clock() + 90
    while True:
        age = queue_age(report("reports/queues")["queues"])
        if age is not None:
            ages.append(age)
        page = report("jobs?kind=sync&limit=200")
        jobs = page["jobs"]
        require(
            not page.get("next_cursor") and len(jobs) == len(accepted), "matrix page"
        )
        if all(j["state"] not in ("queued", "running") for j in jobs):
            break
        require(clock() < deadline, "matrix timeout")
        time.sleep(0.1)
    runs = report("reports/sync-runs?limit=200")["runs"]
    refusals = report("reports/refusals")["refusals"]
    info.update(
        completed=sum(j["state"] == "done" for j in jobs),
        refusals=sum(r["count"] for r in refusals),
        throttling=fixture.throttles,
        last_scan_bytes=fixture.last_scan_bytes,
        throttle_observer="loopback source Scan responses",
        attempts=sum(j["attempts"] for j in jobs),
    )
    require(ages, "no queued sample")
    require(
        fixture.throttles == 4 and sorted(fixture.scans) == sorted(tables),
        "source traffic",
    )
    check_jobs(accepted, next(iter(accepted)), jobs, runs, refusals)


def check_signals(lens, matrix):
    """The local children are fresh and serve only this component phase."""
    count = lens["completed"]
    for field, expected in {
        "admission_requests": count,
        "admission_expired": 0,
        "execution_batches": count,
        "execution_tokens": 5 * count,
        "execution_items": 2 * count,
    }.items():
        key = f'munarium_lens_{field}_total{{stage="reranking"}}'
        if key in lens["signals"]:
            require(lens["signals"][key] == expected, "lens metrics")
    for field, dest in (("admission_wait", "queue_ms"), ("execution", "execution_ms")):
        key = f'munarium_lens_{field}_seconds_total{{stage="reranking"}}'
        seconds = lens["signals"].get(key)
        lens[dest] = None if seconds is None else seconds * 1000
    size = matrix["signals"].get('munarium_matrix_source_pass_bytes{kind="dynamodb"}')
    if size is not None:
        require(size == matrix["last_scan_bytes"], "matrix bytes")
    throttles = matrix["signals"].get("munarium_matrix_source_throttles_total")
    if throttles is not None:
        require(throttles == matrix["throttling"], "matrix metrics")


def components(case, args, root, seal_token, tenant, data):
    data["stage"] = "component startup"
    count = case["matrix_sources"] if case["name"] != "smoke" else 1
    require(0 < count < 200, "matrix sources")
    tables = [f"orchard{i}" for i in range(count)]
    mx_tokens = credentials()
    mx_http, lens_http, mx_ops = address(), address(), address()
    mx = cap.target("http://" + mx_http, None)
    lens = cap.target("http://" + lens_http, None)
    matrix = Process(
        args.matrix,
        root,
        {
            "MUNARIUM_MATRIX_HTTP_ADDR": mx_http,
            "MUNARIUM_MATRIX_OPS_ADDR": mx_ops,
            "MUNARIUM_MATRIX_GRPC_ADDR": "disabled",
            "MUNARIUM_MATRIX_DATABASE_URL": args.matrix_db,
            "MUNARIUM_MATRIX_TLS": "disabled",
            "MUNARIUM_MATRIX_OUTBOUND_TLS": "optional",
            "MUNARIUM_MATRIX_STATIC_TOKENS": static_tokens(
                [mx_tokens], args.tenant_prefix
            ),
            "MUNARIUM_MATRIX_DYNAMODB_LOCAL": "1",
            "MUNARIUM_MATRIX_SERVER_URL": args.target,
            "MUNARIUM_MATRIX_SERVER_TOKEN_REF": "env:CAPACITY_SEAL",
            "CAPACITY_SEAL": seal_token,
        },
    )
    reference = Process(
        args.lens,
        root,
        {
            "LENS_HOST": "127.0.0.1",
            "LENS_PORT": str(lens.port),
            "LENS_TLS": "disabled",
            "LENS_RERANKING_BACKEND": "reference",
            "LENS_EMBEDDING_BACKEND": "disabled",
        },
    )
    with (
        contextlib.closing(matrix),
        contextlib.closing(reference),
        source(tables) as fixture,
    ):
        data["stage"] = "Lens startup"
        reference.start(lens)
        ready = request(lens, "/readyz")
        check_lens(ready)
        info = data["lens"] = {
            "version": ready["version"],
            "sha256": reference.digest,
            "model": MODEL,
            "queue_ms": None,
            "execution_ms": None,
            "driver": {
                "workers": 1,
                "execution_scope": "HTTP round trip including transport",
                "samples": [],
            },
        }
        data["stage"] = "Matrix startup"
        matrix.start(mx)
        meta = data["matrix"] = {
            "version": request(mx, "/version")["version"],
            "sha256": matrix.digest,
            "sources": count,
            "workload_sources": case["matrix_sources"],
            "fixture": "local DynamoDB protocol stand-in",
        }
        data["stage"] = "Matrix assets"
        for table in tables:
            definition = asset(table, f"http://127.0.0.1:{fixture.server_port}/")
            applied = request(mx, "/v1/assets", definition, mx_tokens["rw"])
            require(
                applied["asset_ref"] == table + "@1" and not applied["unchanged"],
                "matrix asset",
            )

        data["stage"] = "components"
        expected = references([tenant])[0]
        rows = data["component_reads"] = []
        with (
            ThreadPoolExecutor(max_workers=1) as sync,
            ThreadPoolExecutor(max_workers=1) as queue,
        ):
            work = sync.submit(matrix_load, mx, mx_tokens, tables, fixture, meta)
            calls = []

            def load(_, i):
                # A pair of requests contends for one driver slot at every deadline.
                pair = [queue.submit(rerank, lens, clock()) for _ in range(2)]
                calls.extend(pair)
                compare_search(tenant, expected)

            elapsed = cap.offer(
                rows, "components", [0], case["rps"], max(5, case["seconds"]), load
            )
            data["phases"]["components"] = dict(cap.summary(rows), seconds=elapsed)
            info["driver"]["samples"] = [call.result() for call in calls]
            info["completed"] = len(calls)
            require(
                len(calls) == 2 * len(rows)
                and all(r["outcome"] == "completed" for r in rows),
                "component reads",
            )
            work.result()
        info["signals"] = cap.component_signals(lens, "lens")
        meta["signals"] = cap.component_signals(
            cap.target("http://" + mx_ops, None), "matrix"
        )
        check_signals(info, meta)
        data["checks"].update(matrix="passed", lens="passed")
        data["not_run"].remove("Matrix")
        data["not_run"].remove("Lens")


def extra_phases(case, args, data, root, server, client, tenants, seal_token, fixture):
    ops = cap.target(args.ops, None)

    def drain():
        for t in tenants:
            client.drain(t.manager)

    components(case, args, root, seal_token, tenants[0], data)
    quota(case, tenants, data)
    data["not_run"].remove("quota")
    data["stage"] = "cold"
    expected = references(tenants)
    drain()
    data["before_cold_stop"] = cap.counters(ops)
    cap.check_loss(data["counters_after"], data["before_cold_stop"])
    client.close()
    old = server.child.pid
    server.close()
    pid = server.start(ops)
    data["cold_counters"] = cap.counters(ops)
    cap.check_loss(dict.fromkeys(data["cold_counters"], 0), data["cold_counters"])
    evidence = data["temperature"] = {
        "previous_pid": old,
        "pid": pid,
        "scope": "First retrieval per tenant on a fresh Server after setup. Warm repeats on that process.",
        "cold": [],
        "warm": [],
    }
    for phase in ("cold", "warm"):
        data["stage"] = phase
        for tenant, result in zip(tenants, expected):
            started = clock()
            compare_search(tenant, result)
            evidence[phase].append((clock() - started) * 1000)
        require(
            server.child.poll() is None and server.child.pid == pid,
            "temperature process",
        )
    drain()
    restart(server, client, ops, tenants[0], data)
    data["restart"]["answer"] = tenants[0].answer(fixture)
    data["not_run"].remove("restart")
    data["stage"] = "audit after restart"
    drain()
    data["final_counters"] = cap.counters(ops)
    cap.check_loss(data["restart"]["after_start"], data["final_counters"])


def run(case, args, data):
    limit_run = getattr(args, "name", None) == "limits"
    if not limit_run:
        data["procedure"] = "local suite"
    data["stage"] = "local startup"
    server_db = database("CAPACITY_SERVER_DATABASE_URL")
    if not limit_run:
        args.matrix_db = database("CAPACITY_MATRIX_DATABASE_URL")
        sv, mx = urlsplit(server_db), urlsplit(args.matrix_db)
        require(sv.port == mx.port and sv.path != mx.path, "database pair")
    pairs = [credentials() for _ in range(max(2, case["tenants"]))]
    prefix = "local" + secrets.token_hex(6)
    args.tenant_prefix = prefix
    seal = secrets.token_hex(24)
    http, ops = address(), address()
    require(all(not a.endswith(":11434") for a in (http, ops)), "reserved port")
    args.target, args.ops = "http://" + http, "http://" + ops
    args.allow_host = None
    args.cache = "see temperature phases"
    with tempfile.TemporaryDirectory() as root:
        server = Process(
            args.server,
            root,
            {
                "MUNARIUM_HTTP_ADDR": http,
                "MUNARIUM_OPS_ADDR": ops,
                "MUNARIUM_GRPC_ADDR": "disabled",
                "MUNARIUM_TLS": "disabled",
                "MUNARIUM_OUTBOUND_TLS": "optional",
                "MUNARIUM_STORE": "postgres",
                "MUNARIUM_SOURCE_STORE": "pg",
                "MUNARIUM_DATABASE_URL": server_db,
                "MUNARIUM_AUTH_MODE": "static",
                "MUNARIUM_STATIC_TOKENS": static_tokens(pairs, prefix)
                + f",{seal}:{prefix}0:rw",
                "MUNARIUM_QUOTA_OPERATORS": cap.sha(pairs[0]["mgmt"].encode()),
                "MUNARIUM_TOKEN_SECRET": secrets.token_hex(32),
                "MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID": prefix,
            },
        )
        args.server_sha256 = server.digest

        def extra(client, tenants, fixture):
            extra_phases(case, args, data, root, server, client, tenants, seal, fixture)

        with contextlib.closing(server):
            if limit_run:
                server.env.update(limits.settings(args, root))
                return limits.run(args, data, server, pairs)
            server.start(cap.target(args.target, None))
            cap.execute(case, args, data, credentials=pairs, extra=extra)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=(*cap.NAMES, "limits"))
    parser.add_argument(
        "--size", choices=("default", "upgrade", "highest"), default="default"
    )
    parser.add_argument("--highest", choices=limits.HIGHEST, action="append")
    parser.add_argument("--full", action="store_true")
    parser.add_argument(
        "--other-load", choices=("unknown", "shared", "quiet"), default="unknown"
    )
    for name in ("server", "matrix", "lens", "output"):
        parser.add_argument(
            "--" + name, type=Path, required=name in ("server", "output")
        )
    for name in ("cpus", "memory-mib", "postgres"):
        parser.add_argument("--" + name, type=int, required=True)
    args = parser.parse_args()
    if min(args.cpus, args.memory_mib, args.postgres) < 1:
        parser.error("invalid hardware or PostgreSQL version")
    try:
        if args.name == "limits":
            if len(args.highest or []) != int(args.size == "highest"):
                parser.error("highest requires exactly one --highest setting")
            args.highest = args.highest[0] if args.highest else None
            return limits.record(args, lambda a, d: run(cap.load("smoke"), a, d))
        if (
            not args.matrix
            or not args.lens
            or args.highest
            or args.size != "default"
            or args.full
            or args.other_load != "unknown"
        ):
            parser.error("normal suite requires Matrix and Lens and no limits options")
        return cap.record(args.output, cap.load(args.name), args, runner=run)
    except (ValueError, OSError):
        parser.error("invalid workload or output unavailable")


if __name__ == "__main__":
    raise SystemExit(main())
