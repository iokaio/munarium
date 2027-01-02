# SPDX-License-Identifier: Apache-2.0
"""One real MCP call on the isolated joined build. Never retry a run."""

import asyncio
import base64
import hashlib
import http.client
import json
import os
import re
import ssl
import sys
import time

import asyncpg


def digest(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


class CheckFailure(Exception):
    pass


def require(ok, step):
    if not ok:
        raise CheckFailure(step)


def request(path, token, body):
    context = ssl.create_default_context(cafile=os.environ["CQ_CA"])
    client = http.client.HTTPSConnection(
        os.environ.get("CQ_HTTPS_HOST", "localhost"), int(os.environ["CQ_HTTPS_PORT"]),
        timeout=100, context=context,
    )
    headers = {"Content-Type": "application/json", "Authorization": "Bearer " + token}
    if path == "/v1/evidence":
        headers["X-Munarium-Uid"] = "sealer"
    else:
        headers.update(
            {
                "Accept": "application/json, text/event-stream",
                "MCP-Protocol-Version": "2026-07-28",
                "Mcp-Method": "tools/call",
                "Mcp-Name": "compute_evidence",
            }
        )
    try:
        client.request("POST", path, json.dumps(body).encode(), headers)
        response = client.getresponse()
        require(response.status in (200, 201), f"HTTP {response.status}")
        return json.loads(response.read(1048576))
    finally:
        client.close()


def call(mode, evidence, **fields):
    reply = request(
        "/mcp/evidence",
        os.environ["CQ_CALLER"],
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
                "name": "compute_evidence",
                "arguments": {
                    "mode": mode,
                    "evidence_id": evidence,
                    **fields,
                },
            },
        },
    )
    require(reply.get("id") == 1 and "error" not in reply, "RPC response")
    result = reply["result"]
    require(not result.get("isError"), "tool response")
    return result["structuredContent"]


def seal(tenant, data):
    manifest = {
        "contract_version": "0.1.0",
        "canon": "canon@1",
        "tenant": tenant,
        "kind": "table",
        "logical_result_hash": digest(data),
        "artifact_hash": digest(data),
        "bytes_len": len(data),
        "media_type": "text/csv; charset=utf-8",
        "source": {"source_id": "fiction", "source_version": 1, "adapter": "postgres"},
        "versions": {"policy": "policy@1"},
        "schema": {
            "columns": [
                {
                    "id": "c1",
                    "name": "station",
                    "type": "string",
                    "nullable": False,
                    "key": True,
                },
                {"id": "c2", "name": "state", "type": "string", "nullable": False},
            ]
        },
        "identity": {"row_id_rule": "keys", "rows": 3},
        "completeness": {"truncated": False},
        "snapshot_vector": [{"source_id": "fiction", "replay_level": "sealed_result"}],
        "execution": {
            "started_at": "2026-01-01T00:00:00Z",
            "ended_at": "2026-01-01T00:00:01Z",
        },
        "authorization_class": {"access_level": 0, "compartments": []},
    }
    result = request(
        "/v1/evidence",
        os.environ["CQ_SEALER"],
        {"manifest": manifest, "bytes_base64": base64.b64encode(data).decode("ascii")},
    )
    require(result["state"] == "committed", "seal")
    return result["evidence_id"]


async def joined():
    tenant = os.environ["CQ_TENANT"]
    db = await asyncpg.connect(
        host="127.0.0.1",
        port=int(os.environ["CQ_PG_PORT"]),
        database=os.environ["CQ_DATABASE"],
        user=os.environ["CQ_READER"],
        password=os.environ["CQ_READER_PASSWORD"],
        command_timeout=10,
        server_settings={"default_transaction_read_only": "on"},
    )
    try:
        queue = await db.fetchval(
            """
            SELECT q.queue_id FROM cq_queue q JOIN cq_gate g USING(queue_id)
            WHERE q.environment_id=$1 AND q.queue_name=$2 AND g.enabled
        """,
            os.environ["CQ_ENVIRONMENT"],
            os.environ["CQ_QUEUE"],
        )
        require(queue is not None, "active queue")
        spent = "SELECT coalesce(sum(spent),0) FROM cq_worker WHERE queue_id=$1"
        before = await db.fetchval(spent, queue)
        data = b'"station","state"\n"a","ready"\n"b","idle"\n"c","ready"\n'
        evidence = seal(tenant, data)
        require(
            call("describe", evidence)["artifact_hash"] == digest(data), "describe hash"
        )
        program = '(rows) => rows.filter(r => r.state === "ready").length'
        require(
            digest(program.encode())
            == "sha256:4a747dba2215a135b4058f12acaf6c51fbe11980e508ef0b599b13878d84a3b4",
            "observer program digest",
        )
        value = call("run", evidence, artifact_hash=digest(data), program=program)
        require(
            value["derived"] is True
            and value["rows"] == 3
            and value["result"] == 2
            and value["evidence_id"] == evidence
            and value["artifact_hash"] == digest(data)
            and value["program_sha256"] == digest(program.encode())
            and value["result_sha256"] == digest(b"2")
            and re.fullmatch("sha256:[0-9a-f]{64}", value["worker"]),
            "derived result",
        )
        require(await db.fetchval(spent, queue) > before, "new worker ticket")
        inv = value["invocation_id"]
        receipt = await db.fetchval(
            """
            SELECT count(*) FROM mcp_invocations i
            JOIN mcp_compute_completions c USING(invocation_id,tenant_id)
            JOIN cq_route r USING(tenant_id)
            WHERE i.invocation_id=$1 AND i.tenant_id=$2 AND r.queue_id=$3
              AND i.tool='compute_evidence' AND i.form='compute_run'
              AND i.outcome='completed' AND c.outcome='completed'
              AND c.artifact_hash=$4 AND c.program_sha256=$5
              AND c.result_sha256=$6 AND c.worker=$7 AND c.evidence_id=$8
        """,
            inv,
            tenant,
            queue,
            digest(data),
            value["program_sha256"],
            value["result_sha256"],
            value["worker"],
            evidence,
        )
        require(receipt == 1, "completion")
        copies = await db.fetchval(
            """
            SELECT count(*) FROM mcp_compute_programs p
            JOIN mcp_compute_completions c USING(tenant_id,invocation_id,evidence_id)
            WHERE p.invocation_id=$1 AND p.tenant_id=$2
              AND 'sha256:' || encode(sha256(p.program),'hex') = c.program_sha256
        """,
            inv,
            tenant,
        )
        require(copies == 1, "program audit")
        end = time.monotonic() + 30
        while await db.fetchval(
            "SELECT EXISTS(SELECT FROM cq_run WHERE invocation_id=$1)", inv
        ):
            require(time.monotonic() < end, "cleanup")
            await asyncio.sleep(0.1)
        phases = await db.fetchval(
            "SELECT array_agg(DISTINCT phase) FROM trial_seen WHERE run_id=$1", inv
        )
        require(
            {"preparing", "waiting", "claimed", "sealed"}.issubset(phases or []),
            "queue transitions",
        )
        hits = await db.fetchval("SELECT sum(matches) FROM trial_seen")
        require(hits == 0, "queue content")
        tables = await db.fetch("""SELECT relname FROM pg_class WHERE relkind='r'
            AND relnamespace=current_schema()::regnamespace AND left(relname,3)='cq_'""")
        require(len(tables) >= 10, "queue table inventory")
        for row in tables:
            name = row["relname"]
            require(re.fullmatch("cq_[a-z0-9_]+", name), "queue table")
            hits += await db.fetchval(
                f"""
                SELECT count(*) FROM "{name}" q, jsonb_each_text(to_jsonb(q)) f,
                    mcp_compute_programs p
                WHERE p.invocation_id=$1 AND p.tenant_id=$2 AND
                    (strpos(f.value,convert_from(p.program,'UTF8'))>0 OR
                     strpos(f.value,encode(p.program,'hex'))>0)
            """,
                inv,
                tenant,
            )
        require(hits == 0, "stored queue content")
        print(
            json.dumps(
                {
                    "joined": "passed",
                    "calls": 1,
                    "completions": 1,
                    "cleanup": True,
                    "program_records": copies,
                    "program_sha256": value["program_sha256"],
                    "worker": value["worker"],
                    "queue_tables": len(tables),
                    "queue_matches": hits,
                }
            )
        )
    finally:
        await db.close()


def report_failure(kind, exc, traceback):
    # Only our own fixed descriptions may appear in a receipt.
    while isinstance(exc, BaseExceptionGroup):
        exc = exc.exceptions[0]
    error = str(exc) if isinstance(exc, CheckFailure) else type(exc).__name__
    print(
        json.dumps(
            {
                "passed": False,
                "error": error,
                "sqlstate": getattr(exc, "sqlstate", None),
            }
        ),
        file=sys.stderr,
    )


if __name__ == "__main__":
    sys.excepthook = report_failure
    asyncio.run(joined())
