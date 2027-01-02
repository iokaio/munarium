# SPDX-License-Identifier: Apache-2.0
"""Standing-link rotation on one real Server, worker and disposable PostgreSQL.

Use the CQ_* settings of check_live.py and install observer.sql. Set
CQ_SERVER_CONTAINER and CQ_WORKER_CONTAINER to the two fixture containers.
Set CQ_TLS_PROBE_CONTAINER to a Python 3 container on the private worker
network with the server/ fixture directory mounted read-only at /tls.
Set CQ_HTTPS_HOST=127.0.0.1 for a worker fixture published only on IPv4 and
include that address in the Server's HTTPS certificate.
The worker must be PID 1 and have exactly one standard place. Its TLS directory
is bind-mounted read-only. Its sibling rotation fixture is in CQ_ROTATION_DIR:

    worker/ca, worker/cert, worker/key       live worker TLS files
    server/compute-ca, server/compute-cert  live Server compute TLS files
    server/rotation/leaf.crt                replacement worker leaf, original CA
    server/rotation/worker.crt              replacement worker leaf, new CA
    server/rotation/server.crt              replacement Server leaf, new CA
    server/rotation/ca.crt                  replacement CA

Mount server/ as /tls. Keep both original leaf keys for this test so a leaf
replacement is atomic. The Server's public HTTPS certificate is independent.
Give the replacement CA a distinct subject and use it as the issuer of both
replacement leaves, so the refusal control exercises an unknown issuer.
The worker fixture needs bash for process observation.
Only use isolated fixture credentials and an empty invocation history.
"""

import asyncio
import json
import os
import re
import ssl
import subprocess
import sys
import time
from pathlib import Path

import asyncpg

from check_live import call, digest, report_failure, require, seal


DATA = b'"station","state"\n"a","ready"\n"b","idle"\n"c","ready"\n'
PROGRAM = '''rows => {
    let checksum = 0;
    for (let i = 0; i < 100000; i++) checksum += i % 3;
    return checksum === 99999 ? rows.filter(r => r.state === "ready").length : -1;
}'''
SUCCESSES = "compute_success_total"
FAILURES = "compute_failures_total"
TLS_PROBE = """
import socket, ssl, sys

context = ssl.create_default_context(cafile=sys.argv[1])
context.minimum_version = context.maximum_version = ssl.TLSVersion.TLSv1_2
context.load_cert_chain(sys.argv[2], '/tls/key')
context.set_alpn_protocols(['h2'])
try:
    with socket.create_connection(('worker', 50052), timeout=2) as tcp:
        with context.wrap_socket(tcp, server_hostname='worker') as tls:
            sys.stdout.buffer.write(tls.getpeercert(binary_form=True))
except ssl.SSLError as error:
    if error.reason == 'TLSV1_ALERT_UNKNOWN_CA':
        raise SystemExit(48)
    raise SystemExit(1)
"""


def command(container, *args, input=None, check=True):
    return subprocess.run(
        ["docker", "exec", "-i", container, *args], input=input,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=check, timeout=4,
    )


def child_watcher(worker):
    # Stop only the first direct worker child. Return its PID to the driver,
    # which resumes it explicitly before waiting for either response.
    script = r'''
    echo armed
    while true; do
        for file in /proc/1/task/*/children; do
            read -r children < "$file" || :
            set -- $children
            if test "$#" = 1 && test "$1" -gt 1 && kill -STOP "$1"; then
                echo "$1"
                exit 0
            fi
        done
        sleep .004
    done
    '''
    return asyncio.create_subprocess_exec(
        "docker", "exec", worker, "timeout", "12", "bash", "-c", script,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
    )


async def observe(check, label, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if result := await check():
            return result
        await asyncio.sleep(0.05)
    require(False, label)


def sockets(server):
    state = command(server, "cat", "/proc/net/tcp", "/proc/net/tcp6").stdout
    return {
        (fields[1], fields[2], fields[9])
        for line in state.splitlines()
        if len(fields := line.split()) > 9
        and fields[2].endswith(b":C384")  # TCP 50052
        and fields[3] == b"01"  # ESTABLISHED
    }


def metric(worker, name):
    response = command(
        worker, "bash", "-ec",
        "exec 3<>/dev/tcp/127.0.0.1/9091; "
        "printf 'GET /metrics HTTP/1.1\\r\\nHost: localhost\\r\\nConnection: close\\r\\n\\r\\n' >&3; cat <&3",
    ).stdout
    found = re.search(rb"^" + name.encode() + rb" ([0-9]+)$", response, re.MULTILINE)
    require(found is not None, "worker metric missing")
    return int(found[1])


def authenticate(probe, root, identity, expected, peer=None):
    # In TLS 1.2 the listener finishes the handshake only after checking the
    # client's identity. The actual standing link uses Server's normal TLS.
    cert = command(
        probe, "python", "-B", "-c", TLS_PROBE, root, identity, check=False,
    )
    if not expected:
        return cert.returncode == 48
    if cert.returncode != 0 or not cert.stdout:
        return False
    if peer is None:
        return True
    return cert.stdout == ssl.PEM_cert_to_DER_cert(peer.decode("ascii"))


def install(path, contents):
    stage = path.with_suffix(".next")
    stage.write_bytes(contents)
    stage.replace(path)


async def overlap(db, server, worker, evidence, replace):
    monitor = await child_watcher(worker)
    calls = []
    child = None
    try:
        require((await asyncio.wait_for(monitor.stdout.readline(), 5)).strip() == b"armed", "child watcher")
        print("child watcher armed", flush=True)
        calls.append(asyncio.create_task(asyncio.to_thread(run, evidence)))
        try:
            pid = (await asyncio.wait_for(monitor.stdout.readline(), 12)).strip()
        except TimeoutError:
            pid = b""
        if not pid.isdigit():
            states = await db.fetch("SELECT state, count(*) FROM cq_run GROUP BY state")
            if calls[0].done() and not calls[0].cancelled():
                error = calls[0].exception()
                print("first call before child observation:", type(error).__name__ if error else "completed", flush=True)
                if isinstance(error, Exception):
                    raise error
            print("queue states before child observation:", [tuple(row) for row in states], flush=True)
        require(pid.isdigit() and int(pid) > 1, "active child")
        child = pid.decode("ascii")
        print("active worker child held", flush=True)
        # The standard program's own wall clock is ten seconds. Give the
        # fixture one shorter shared window rather than restarting it per step.
        async with asyncio.timeout(8):
            calls.append(asyncio.create_task(asyncio.to_thread(run, evidence)))

            async def states():
                rows = await db.fetch("""SELECT invocation_id, state FROM cq_run
                    WHERE state='sealed' OR (state='waiting' AND source_ready)""")
                active = {row["state"]: str(row["invocation_id"]) for row in rows}
                if len(rows) == 2 and active.keys() == {"sealed", "waiting"}:
                    return active
                return None

            invocation = await observe(states, "one active and one queued", 3)
            original = await asyncio.to_thread(sockets, server)
            require(original, "original TLS sockets")
            begin = time.monotonic()
            print("active and queued invocation observed before replacement", flush=True)
            original.update(await replace())
    finally:
        if child is not None:
            command(worker, "bash", "-ec", 'grep -qw "$1" /proc/1/task/*/children && kill -CONT "$1"', "resume", child)
        if monitor.returncode is None:
            try:
                monitor.kill()
            except ProcessLookupError:
                pass
        await monitor.wait()
    left, right = await asyncio.wait_for(asyncio.gather(*calls), 40)
    require([left, right] == [invocation["sealed"], invocation["waiting"]], "overlapping runs completed once in order")

    async def retired():
        return not (sockets(server) & original)

    close_budget = 60 - (time.monotonic() - begin)
    await observe(retired, "old TLS sockets close within 60 seconds", close_budget)
    print(json.dumps({"runs": [left, right], "old_sockets": len(original),
                      "closed_within_seconds": round(time.monotonic() - begin, 3)}), flush=True)
    return [left, right]


def run(evidence):
    result = call("run", evidence, artifact_hash=digest(DATA), program=PROGRAM)
    require(result["derived"] is True and result["result"] == 2, "run result")
    return result["invocation_id"]


async def main():
    worker = os.environ["CQ_WORKER_CONTAINER"]
    server = os.environ["CQ_SERVER_CONTAINER"]
    probe = os.environ["CQ_TLS_PROBE_CONTAINER"]
    base = Path(os.environ["CQ_ROTATION_DIR"])
    roots = base / "worker" / "ca"
    leaf = base / "worker" / "cert"
    material = base / "server" / "rotation"
    tenant = os.environ["CQ_TENANT"]
    db = await asyncpg.connect(
        host="127.0.0.1", port=int(os.environ["CQ_PG_PORT"]), database=os.environ["CQ_DATABASE"],
        user=os.environ["CQ_READER"], password=os.environ["CQ_READER_PASSWORD"], command_timeout=5,
        server_settings={"default_transaction_read_only": "on"},
    )
    try:
        require(not await db.fetchval("SELECT EXISTS(SELECT FROM mcp_compute_completions)"), "empty completion history")
        evidence = await asyncio.to_thread(seal, tenant, DATA)
        print("rotation table sealed", flush=True)

        async def ready():
            return metric(worker, "compute_control_peers") == 1 and bool(sockets(server))

        await observe(ready, "initial standing worker link", 30)
        before = metric(worker, SUCCESSES)
        failures = metric(worker, FAILURES)

        async def replace_leaf():
            replacement = (material / "leaf.crt").read_bytes()
            install(leaf, replacement)

            async def reloaded():
                return await asyncio.to_thread(authenticate, probe, "/tls/ca", "/tls/cert", True,
                                               replacement.strip().replace(b"\r\n", b"\n"))

            await observe(reloaded, "new leaf presented with the original CA", 5)

        async def replace_credentials():
            await replace_leaf()
            retiring = await asyncio.to_thread(sockets, server)
            new_root = (material / "ca.crt").read_bytes()
            install(base / "server" / "compute-cert", (material / "server.crt").read_bytes())
            require(
                await asyncio.to_thread(authenticate, probe, "/tls/ca", "/tls/rotation/server.crt", False),
                "worker still trusting only the old CA refuses the new leaf",
            )
            print("old-CA-only worker refused the new Server leaf", flush=True)
            install(roots, new_root)
            install(leaf, (material / "worker.crt").read_bytes())
            install(base / "server" / "compute-ca", new_root)

            async def trusts_new_ca():
                return await asyncio.to_thread(authenticate, probe, "/tls/rotation/ca.crt", "/tls/rotation/server.crt", True)

            await observe(trusts_new_ca, "worker loaded the new certificate and CA", 5)
            return retiring

        calls = await overlap(db, server, worker, evidence, replace_credentials)
        require(authenticate(probe, "/tls/rotation/ca.crt", "/tls/cert", False), "old Server leaf refused by the new CA")
        require(authenticate(probe, "/tls/rotation/ca.crt", "/tls/rotation/server.crt", True), "new Server leaf accepted")
        calls.append(await asyncio.to_thread(run, evidence))
        require(len(set(calls)) == len(calls), "unique invocations")
        require(metric(worker, SUCCESSES) - before == len(calls), "worker success count matches real runs")
        require(metric(worker, FAILURES) == failures, "no extra failed worker execution")
        rows = await db.fetch("""
            SELECT c.invocation_id, c.outcome, count(t.run_id) AS dispatches
            FROM mcp_compute_completions c
            LEFT JOIN trial_seen t ON t.run_id=c.invocation_id AND t.phase='sealed'
            WHERE c.tenant_id=$1 GROUP BY c.invocation_id,c.outcome
            """, tenant)
        require({str(row["invocation_id"]) for row in rows} == set(calls) and len(rows) == len(calls)
                and all(row["outcome"] == "completed" and row["dispatches"] == 1 for row in rows),
                "one dispatch seal and one completion per invocation")
        print(json.dumps({"rotation": "passed", "dispatches": len(rows), "completions": len(rows)}), flush=True)
    finally:
        await db.close()


if __name__ == "__main__":
    sys.excepthook = report_failure
    asyncio.run(main())
