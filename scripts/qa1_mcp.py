# SPDX-License-Identifier: Apache-2.0
"""QA1's versioned, single-table MCP client. The model has no other tools."""

from hashlib import sha256
from http.client import HTTPConnection, HTTPException
from itertools import islice
import json
import os
import re
import time

from frozen_eval import digest, require
from qa1_benchmark import _read_json, strict_json
from qa1_tables import QUESTIONS, SIZES, columns, identity, names, records

VERSION = "qa1-evidence/1"
MODERN, LEGACY = REVISIONS = ("2026-07-28", "2025-11-25")
KIND = "io.munarium/result"
PROBLEM = "io.munarium/problem"
COMPUTE, READ = "compute_evidence", "get_evidence"
PAGE = 120
CORRECT = {"program-invalid", "program-failed", "program-limit"}
LATER = {"compute-timeout", "compute-unavailable", "overloaded"}
EXAMPLE = b'"dome","state"\n"west","queued"\n"east","queued"\n"west","ready"\n"west","done"\n'
PROGRAM = """(rows) => {
  const counts = {};
  for (const r of rows) {
    if (r.state === "queued" || r.state === "ready") {
      counts[r.dome] = (counts[r.dome] ?? 0) + 1;
    }
  }
  return counts;
}"""


def compact(value):
    text = json.dumps(value, separators=(",", ":"), ensure_ascii=False, allow_nan=False)
    return text.encode("utf-8", "backslashreplace").decode()


class TransportStop(Exception):
    """The network call did not complete. Continuing requires a new decision."""


def fixture_target(name):
    pinned = _read_json(QUESTIONS.with_name("fixtures.json"))["tables"][name]
    return dict(name=name, evidence_id="fiction-" + name, rows=SIZES[name], **pinned)


def local_request(origin, token, method, path, headers, body):
    match = re.fullmatch(r"http://127\.0\.0\.1:([0-9]{1,5})", origin)
    require(match and 0 < int(match[1]) <= 65535 and token, "expected a loopback test service")
    conn = HTTPConnection("127.0.0.1", int(match[1]), timeout=30)
    try:
        conn.request(method, path, body, dict(headers, Authorization="Bearer " + token))
        response = conn.getresponse()
        data = response.read(2**21 + 1)
        require(len(data) <= 2**21, "reply too large")
        if response.length:
            raise TransportStop("incomplete HTTP body")
        return response.status, strict_json(data.decode()) if data else None
    except (OSError, HTTPException) as error:
        raise TransportStop(type(error).__name__) from None
    finally:
        conn.close()


def loopback(arm):
    token = os.environ["CM5_CODE_TOKEN" if arm == "compute" else "CM5_READ_TOKEN"]

    def post(headers, request):
        return local_request(os.environ["CM5_URL"], token, "POST", "/mcp/evidence",
                             headers, compact(request).encode())
    return post


class Client:
    def __init__(self, revision, arm, target, post, record):
        require(revision in REVISIONS and arm in ("compute", "paging"), "unknown client")
        self.revision, self.arm, self.target = revision, arm, target
        self.post, self.record = post, record
        self.number = self.cursor = self.delivered = 0
        self.derived = self.started = self.connected = self.finished = False
        self.previous = set()
        self.evidence = target["evidence_id"]
        self.page_limit = 16 if target.get("name") == "wide" else PAGE

    def rpc(self, method, **params):
        self.number += 1
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                   "MCP-Protocol-Version": self.revision}
        if self.revision == MODERN:
            headers["Mcp-Method"] = method
            if method == "tools/call":
                headers["Mcp-Name"] = params["name"]
            params["_meta"] = {"io.modelcontextprotocol/protocolVersion": MODERN,
                               "io.modelcontextprotocol/clientCapabilities": {}}
        request = dict(jsonrpc="2.0", method=method, params=params)
        notification = method == "notifications/initialized"
        if not notification:
            request["id"] = self.number
        start = time.monotonic()
        status, reply = self.post(headers, request)
        self.record(dict(headers=headers, request=request, status=status, reply=reply,
                         elapsed_ms=round((time.monotonic() - start) * 1000)))
        if notification:
            require(status == 202 and reply is None, "notification failed")
            return
        require(status == 200 and isinstance(reply, dict) and reply.get("jsonrpc") == "2.0"
                and type(reply.get("id")) is int and reply["id"] == self.number
                and "error" not in reply and isinstance(reply.get("result"), dict), "RPC failed")
        return reply["result"]

    def connect(self):
        if self.revision == MODERN:
            hello = self.rpc("server/discover")
            require(MODERN in hello["supportedVersions"], "discovery failed")
        else:
            hello = self.rpc("initialize", protocolVersion=LEGACY, capabilities={},
                             clientInfo={"name": "qa1-evidence", "version": "1"})
            require(hello["protocolVersion"] == LEGACY, "negotiation failed")
            self.rpc("notifications/initialized")
        require("tools" in hello["capabilities"], "no tools")
        self.listing = self.rpc("tools/list")
        tools = self.listing["tools"]
        expected = [READ] if self.arm == "paging" else [COMPUTE, READ]
        require(sorted(t["name"] for t in tools) == expected, "unexpected tool set")
        for t in tools:
            if t["name"] == COMPUTE:
                require(isinstance(t.get("outputSchema"), dict) and t["outputSchema"],
                        "missing compute output schema")
        selected = next(t for t in tools if t["name"] == (READ if self.arm == "paging" else COMPUTE))
        self.tool = {key: selected[key] for key in ("name", "description", "inputSchema")}
        self.connected = True

    def _call(self, kind, **args):
        tool = COMPUTE if self.arm == "compute" else READ
        envelope = self.rpc("tools/call", name=tool, arguments=dict(evidence_id=self.evidence, **args))
        data, meta = envelope["structuredContent"], envelope["_meta"]
        require(digest(data) == digest(strict_json(envelope["content"][0]["text"])),
                "inconsistent text and structured replies")
        if envelope["isError"] is True:
            slug = meta[PROBLEM]
            require(meta[KIND] == "problem" and data["type"].split("/")[-1] == slug
                    and "result" not in data, "invalid problem")
            return data, slug
        require(envelope["isError"] is False and meta[KIND] == kind, "wrong marking")
        require(data["evidence_id"] == self.evidence, "wrong evidence")
        if tool == COMPUTE:
            require(data["profile"] == "codemode-v1" and data["mode"] == args["mode"]
                    and data["rows"] == self.target["rows"]
                    and data["coverage"]["truncated"] is False, "wrong computation")
        if "rows" not in args:
            require(data["artifact_hash"] == self.target["artifact_hash"], "wrong table")
        return data, None

    def start(self):
        require(self.connected and not self.started, "wrong call order")
        if self.arm == "compute":
            data, error = self._call("projection", mode="describe")
            require(not error and data["computable"] is True and "derived" not in data,
                    "fixture cannot be computed")
        else:
            data, error = self._call("native")
            require(not error and data["identity"]["rows"] == self.target["rows"]
                    and data["completeness"]["truncated"] is False, "wrong manifest")
        self.started = True
        return data

    def compute(self, program):
        require(self.started and self.arm == "compute" and not self.finished
                and isinstance(program, str) and 0 < len(program.encode()) <= 8192
                and program not in self.previous, "program not permitted")
        self.previous.add(program)
        args = dict(mode="run", artifact_hash=self.target["artifact_hash"], program=program)
        data, problem = self._call("derived", **args)
        if problem in LATER:
            time.sleep(1)
            data, problem = self._call("derived", **args)
        self.finished = bool(problem) and problem not in CORRECT
        if not problem:
            require(data["derived"] is True and "result" in data and
                    data["program_sha256"] == "sha256:" + sha256(program.encode()).hexdigest(),
                    "result not bound to program")
            require("worker" not in self.target or data["worker"] == self.target["worker"],
                    "worker changed")
            self.derived = True
        return data

    def page(self, limit=PAGE, cursor=None):
        require(self.started and self.arm == "paging" and not self.finished, "page not permitted")
        self.cursor = self.cursor if cursor is None else cursor
        require(type(limit) is int and 1 <= limit <= self.page_limit and type(self.cursor) is int
                and 0 <= self.cursor < self.target["rows"] and self.delivered + limit <= 2 * PAGE,
                "page outside allowance")
        data, error = self._call("projection", rows=dict(cursor=self.cursor, limit=limit))
        require(not error and data["from"] == self.cursor and data["total"] == self.target["rows"]
                and len(data["rows"]) == min(limit, data["total"] - self.cursor), "incomplete page")
        self.cursor += len(data["rows"])
        self.delivered += len(data["rows"])
        self.finished = self.delivered == 2 * PAGE
        at_end = self.cursor == data["total"]
        require(data["has_more"] is (not at_end) and
                data["next_cursor"] == (None if at_end else self.cursor), "wrong cursor")
        return data

    def display(self, final):
        source = ("Computed over" if self.derived else
                  "Read from" if self.cursor else "No computed value for")
        return f"{source} {self.evidence} ({self.target['artifact_hash']}). Client answer: {final}"


class ScriptedServer:
    """Supply protocol fixtures, never evaluate a program locally."""

    def __init__(self, problems=(), arm="compute", name="small"):
        self.target = fixture_target(name)
        self.problems = iter(problems)
        self.arm = arm

    def __call__(self, headers, request):
        method = request["method"]
        if method == "notifications/initialized":
            return 202, None
        if method == "server/discover":
            value = dict(supportedVersions=list(REVISIONS), capabilities={"tools": {}})
        elif method == "initialize":
            value = dict(protocolVersion=LEGACY, capabilities={"tools": {}})
        elif method == "tools/list":
            tools = [dict(name=READ)]
            if self.arm == "compute":
                tools.append(dict(name=COMPUTE, outputSchema={"type": "object"}))
            for tool in tools:
                tool.update(description="Scripted evidence fixture", inputSchema={"type": "object"})
            value = dict(tools=tools)
        else:
            value = self.tool(request["params"]["arguments"])
        return 200, dict(jsonrpc="2.0", id=request["id"], result=value)

    def tool(self, args):
        name = self.target["name"]
        info = dict(evidence_id=self.target["evidence_id"], artifact_hash=self.target["artifact_hash"])
        count = self.target["rows"]
        problem = None
        if "rows" in args:
            start, limit = args["rows"]["cursor"], args["rows"]["limit"]
            rows = [dict(zip(names(name), r)) for r in islice(records(name), start, start + limit)]
            end = start + len(rows)
            data = {"from": start, "rows": rows, "total": count, "has_more": end < count,
                    "next_cursor": end if end < count else None, "evidence_id": info["evidence_id"]}
            kind = "projection"
        elif "mode" not in args:
            data = dict(**info, identity=dict(rows=count), completeness=dict(truncated=False),
                        schema=dict(columns=columns(name)))
            kind = "native"
        else:
            data = dict(**info, mode=args["mode"], profile="codemode-v1", rows=count,
                        coverage=dict(truncated=False, rows_excluded=None, denied_columns=None, masked=None))
            if args["mode"] == "describe":
                data.update(computable=True, declarations=compact(columns(name)), limits=dict(rows=100000))
                kind = "projection"
            else:
                problem = next(self.problems, None)
                if problem:
                    data = dict(type="https://munarium.ioka.io/problems/" + problem)
                    kind = "problem"
                else:
                    require(args["program"] in ("(rows) => rows.length", "(r) => r.length"),
                            "unscripted program")
                    data.update(derived=True, result=count, worker="sha256:" + "0" * 64,
                                result_sha256=digest(count), invocation_id="fiction",
                                program_sha256="sha256:" + sha256(args["program"].encode()).hexdigest())
                    kind = "derived"
        meta = {KIND: kind}
        if problem:
            meta[PROBLEM] = problem
        return {"structuredContent": data, "content": [{"type": "text", "text": compact(data)}],
                "isError": bool(problem), "_meta": meta}


def outside(path):
    path = path.resolve()
    require(not any((p / ".git").exists() for p in (path, *path.parents)),
            "choose a private directory outside every checkout")
    return path


def qualify(directory):
    """Run the roadmap example through a local candidate. Never reads a model key."""
    directory = outside(directory)
    directory.mkdir(parents=True)
    target = dict(evidence_id=os.environ["CM5_EVIDENCE_ID"], rows=4, **identity(EXAMPLE))
    for revision in REVISIONS:
        for arm in ("compute", "paging"):
            with (directory / f"{revision}-{arm}.jsonl").open("x", encoding="utf-8") as stream:
                def record(event):
                    stream.write(compact(event) + "\n")
                    stream.flush()

                client = Client(revision, arm, target, loopback(arm), record)
                client.connect()
                client.start()
                if arm == "compute":
                    result = client.compute(PROGRAM)
                    expected = {"east": 1, "west": 2}
                    require(client.derived and result["result"] == expected and
                            result["result_sha256"] == digest(expected), "wrong example result")
                    answer = result["result"]
                else:
                    rows = client.page(2)["rows"] + client.page(2)["rows"]
                    require([[r["dome"], r["state"]] for r in rows] ==
                            [["west", "queued"], ["east", "queued"], ["west", "ready"], ["west", "done"]],
                            "wrong example rows")
                    answer = {z: sum(r["dome"] == z and r["state"] in ("queued", "ready")
                                     for r in rows) for z in ("east", "west")}
                final = compact(dict(standing="uncertain", value=answer))
                view = client.display(final)
                require(view.startswith("Computed over" if arm == "compute" else "Read from")
                        and final in view, "presentation changed")
                record(dict(client=VERSION, revision=revision, display=view, final=final))
    return dict(client=VERSION, revisions=REVISIONS, example="passed")
