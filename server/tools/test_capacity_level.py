# SPDX-License-Identifier: Apache-2.0
"""Offline controls for the level cases of the capacity runner.

The short runs here go against a stand-in on the loopback interface that keeps
its own log of every request. They show that the runner counts right. They are
not measurements of a Server.
"""

import argparse
import base64
import contextlib
import hashlib
import io
import json
import multiprocessing
import os
import re
import socket
import struct
import sys
import tempfile
import threading
import time
import types
import unittest
import zipfile
import zlib
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest.mock import patch

import capacity as cap

PROBLEM = "https://munarium.ioka.io/problems/"


class StandIn(ThreadingHTTPServer):
    """Answers the routes of the mix and logs what it did with each request."""

    daemon_threads = True

    def __init__(
        self,
        *,
        refuse_search=0,
        refusal_ids=False,
        fail_append=0,
        vanished_append=0,
        unrecorded_read=0,
        refused_read=0,
        dropped_from_read=0,
        pending_read=0,
        foreign_fact=0,
        wrong_session=0,
        damaged_original=0,
        partial_original=0,
        wrong_result=0,
        busy_worker=0,
        busy_record=503,
        other_reply=(0, 1),
        odd_reply=(0, ""),
        no_code_mode="",
        old_facts=False,
        stored_quota=0,
        other_runbook=0,
        refuse_upload=0,
        lost_fact="",
        added_fact="",
        same_version=0,
        unfit_probe=False,
        postgres_answer=0,
        not_open=0,
        search_servers=0,
        missing_vector=0,
        earlier_index=0,
        few_passages=0,
        unscored=0,
        one_hit=False,
        latest=False,
        reads_as="keyed",
        checked=1,
        replaced=False,
    ):
        super().__init__(("127.0.0.1", 0), Handler)
        # The words of each search and turn, with the collection of a search.
        self.asked = []
        self.faults = {
            "search": refuse_search,
            "ids": refusal_ids,
            "append": fail_append,
            "vanished": vanished_append,
            "read": unrecorded_read,
            "refused": refused_read,
            "dropped": dropped_from_read,
            "pending": pending_read,
            "fact": foreign_fact,
            "turn": wrong_session,
            "original": damaged_original,
            "partial": partial_original,
            "compute": wrong_result,
            "busy": busy_worker,
            "record": busy_record,
            "reply": other_reply,
            "odd": odd_reply,
            "offer": no_code_mode,
            "old": old_facts,
            "quota": stored_quota,
            "runbook": other_runbook,
            "upload": refuse_upload,
            "lost": lost_fact,
            "added": added_fact,
            "version": same_version,
            "probe": unfit_probe,
            "postgres": postgres_answer,
            "not_open": not_open,
            "search_servers": search_servers,
            "vector": missing_vector,
            "earlier": earlier_index,
            "few": few_passages,
            "unscored": unscored,
            "one_hit": one_hit,
            "latest": latest,
            "reads_as": reads_as,
            "checked": checked,
            "replaced": replaced,
        }
        self.scraped = 0
        # How the checks of each append read the lineage.
        self.reads = dict.fromkeys(cap.READS, 0)
        self.lock = threading.Lock()
        self.log = {}
        self.records = []
        self.seen = dict.fromkeys(
            (
                "search",
                "append",
                "read",
                "turn",
                "original",
                "compute",
                "learned",
                "taught",
            ),
            0,
        )
        # The sources of learned vectors by their name, what each collection
        # says of its own, and the builds.
        self.sources = {}
        self.bindings = {}
        self.jobs = {}
        # Of an installation that serves from index parts: the selector of
        # each collection, the places of each version's parts with their
        # generation, and what was asked of both, in order.
        self.rollouts = {}
        self.parts = {}
        self.switched = []
        self.disclosed = 0
        # Uploads that arrived, and the bytes of the documents that each
        # credential has stored.
        self.uploads = 0
        self.stored = Counter()
        # Facts of the build that arrived, and lineages that were asked for.
        self.fills = 0
        self.versions = 0
        self.tables = {}
        self.providers = []
        self.refused = 0
        self.documents = {}
        self.facts = {}
        self.public = {}
        self.runbooks = {}
        self.sessions = {}
        self.answer = "Cedar stand-in"

    def handle_error(self, request, client_address):
        # A writer that was stopped leaves its connection; that is no fault.
        if not isinstance(sys.exc_info()[1], ConnectionError):
            super().handle_error(request, client_address)

    def note(self, **entry):
        # Three records share each instant, as rows of one batch do.
        self.records.append(dict(entry, created_at=str(len(self.records) // 3)))

    def number(self, kind):
        with self.lock:
            self.seen[kind] += 1
            return self.seen[kind]


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(
        self,
        status,
        data,
        *,
        record=True,
        content="application/json",
        digest=None,
        noted=None,
    ):
        """`record` None sends no request ID and False an ID without a record.
        `noted` is the status of the record where it is not the HTTP status."""
        server = self.server
        raw = data if isinstance(data, bytes) else json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", content)
        self.send_header("Content-Length", str(len(raw)))
        if digest:
            self.send_header("x-content-sha256", digest)
        if record is not None and not self.path.startswith("/v1/reports/audit"):
            with server.lock:
                request = f"r{len(server.log)}"
                server.log[request] = (self.path, status)
                uid = self.headers["X-Munarium-Uid"]
                if len(server.log) % 7 == 0:
                    server.note(uid="system", status=200)
                if record == "pending":
                    server.note(request_id=request, uid=uid)
                elif record:
                    server.note(request_id=request, uid=uid, status=noted or status)
            self.send_header("x-munarium-request-id", request)
        self.end_headers()
        self.wfile.write(raw)

    def problem(self, status, slug, *, record=True, detail=""):
        body = {"type": PROBLEM + slug, "status": status, "detail": detail}
        self.reply(status, body, record=record, content="application/problem+json")

    def tool(self, content, *, number=1, record=True, noted=None):
        """The reply of an MCP tool: a result, or a refusal inside a good reply.
        A refusal that the tool recorded is recorded with its own status."""
        result = {"structuredContent": content}
        if "type" in content:
            slug = content["type"].removeprefix(PROBLEM)
            result.update(isError=True, _meta={"io.munarium/problem": slug})
            noted = noted or content["status"]
        reply = {"jsonrpc": "2.0", "id": number, "result": result}
        self.reply(200, reply, record=record, noted=noted)

    def odd(self, kind):
        """A good HTTP reply that is no answer to the call."""
        refusal = {"type": PROBLEM + "overloaded", "status": 503}
        meta = {"io.munarium/problem": "overloaded"}
        result = {"isError": True, "structuredContent": refusal, "_meta": meta}
        if kind == "list":
            return self.reply(200, [{"jsonrpc": "2.0", "id": 1, "result": result}])
        if kind == "content":
            result["structuredContent"] = ["busy"]
        elif kind == "meta":
            result["_meta"] = ["overloaded"]
        elif kind == "flag":
            result["isError"] = "yes"
        self.reply(200, {"jsonrpc": "2.0", "id": 1, "result": result}, noted=503)

    def passage(self, col, query=""):
        # The document that the query names by its folio, else the first.
        rows = self.server.documents[col]
        asked = re.search(r"(\d{6}) [0-9a-f]{64}$", query)
        found = [r for r in rows if asked and r[0] == int(asked[1])]
        if self.server.faults["latest"] and col in self.server.bindings:
            # An index may rank any of its documents first.
            found = rows[-1:]
        _, source, digest, text, _, name = (found or rows)[0]
        hit = {
            "source_id": source,
            "source_path": f"{col}/{name}",
            "source_content_hash": digest,
            "chunk_id": f"chunk-{source}",
            "text": text,
        }
        envelope = {
            "index_version": "one",
            "event_watermark": 0,
            "provider_fingerprint": "local/local-hash@1/256",
            "chunk_ids": [hit["chunk_id"]],
            "source_ids": [source],
            "source_paths": [hit["source_path"]],
            "source_content_hashes": [digest],
        }
        held = self.server.bindings.get(col)
        if held and held["state"] == "enrolled":
            envelope["index_version"] = held["active_index_id"]
            envelope["provider_fingerprint"] = f"endpoint/{self.space(held)}/768"
        return hit, envelope

    def space(self, held):
        """The semantic space of a binding: other for another source."""
        source = self.server.sources[held["provider_config"]].encode()
        return "sem-" + cap.sha(source)[:8]

    def binding(self, col):
        """What a collection says of its learned vectors."""
        held = self.server.bindings.get(col)
        if not held:
            return self.problem(404, "not-found")
        said = {k: v for k, v in held.items() if k != "known"}
        said.update(
            embedding={"model": cap.EMBED},
            rerank={"model": cap.RERANK},
            stages=[
                {
                    "stage": "embedding",
                    "state": "ready",
                    "policy": "require",
                    "identity": self.space(held),
                },
                {
                    "stage": "reranking",
                    "state": "ready",
                    "policy": held.get("policy", "require"),
                },
            ],
        )
        self.reply(200, said)

    def vectors(self, col, count):
        """Ask the source of a collection for `count` vectors, 32 at a time
        as the Server does, and say how many it gave."""
        held = self.server.bindings[col]
        origin = cap.target(self.server.sources[held["provider_config"]], None)
        texts = [f"{col} passage {n}" for n in range(count)]
        given = 0
        for at in range(0, count, 32):
            part = {"model": cap.EMBED, "input": texts[at : at + 32]}
            with contextlib.closing(cap.connect(origin, 10)) as conn:
                conn.request("POST", "/v1/embeddings", json.dumps(part))
                rows = json.loads(conn.getresponse().read())["data"]
            given += sum(len(row["embedding"]) == cap.DIMENSIONS for row in rows)
        return given

    def bearer(self):
        return self.headers["Authorization"].removeprefix("Bearer ")

    def versions(self, col):
        """The index versions of a collection that may still be asked for."""
        held = self.server.bindings.get(col, {})
        return sorted({"one", *held.get("known", ())})

    def built(self, index):
        """A build leaves new parts of a version in the staged place."""
        with self.server.lock:
            places = self.server.parts.setdefault(index, {})
            if "serving" not in places:
                places["staged"] = 1

    def do_GET(self):
        server = self.server
        path, _, query = self.path.partition("?")
        if path == "/v1/collections":
            rows = [{"name": col, "id": "id-" + col} for col in server.documents]
            return self.reply(200, {"collections": rows})
        if path.startswith("/v1/retrieval-rollout/collection/"):
            row = server.rollouts.get(path.rsplit("/", 1)[1])
            return self.reply(200, row) if row else self.problem(404, "not-found")
        if path.startswith("/v1/index-artifacts/"):
            places = server.parts.get(path.rsplit("/", 1)[1], {})
            rows = [{"slot": k, "generation": v} for k, v in places.items()]
            return self.reply(200, {"bindings": rows})
        if path == "/metrics":
            with server.lock:
                server.scraped += 1
                process = server.scraped if server.faults["replaced"] else 0
                lines = [
                    'munarium_build_info{version="test"} 1',
                    "munarium_interactions_queue_depth 0",
                    f"munarium_claims_checked {server.faults['checked']}",
                    f'munarium_process_info{{process="{process}"}} 1',
                ] + [
                    f'munarium_gate_reads_total{{read="{read}"}} {count}'
                    for read, count in server.reads.items()
                ]
                if 0 < server.faults["dropped"] <= server.seen.get("read", 0):
                    lines.append("munarium_interactions_dropped_total 1")
            text = "\n".join(["# HELP text", *lines, ""]).encode()
            self.reply(200, text, record=None, content="text/plain")
        elif path == "/v1/reports/audit":
            fields = dict(pair.split("=") for pair in query.split("&"))
            size = int(fields["limit"])
            with server.lock:
                if "cursor" in fields:
                    end = int(fields["cursor"])
                elif "before" in fields:
                    # The older parameter is a time: it leaves out its whole instant.
                    end = 3 * int(fields["before"])
                else:
                    end = len(server.records)
                entries = server.records[max(0, end - size) : end][::-1]
            more = end > size
            page = {
                "entries": entries,
                "next_cursor": str(end - size) if more else None,
                "next_before": entries[-1]["created_at"] if more else None,
            }
            self.reply(200, page)
        elif path.startswith("/v1.2/collections/"):
            # An original is served only as cited: collection, source, digest
            # and the index version of the citation. The address takes the
            # collection's ID; the Server knows no name there.
            _, _, _, ident, _, source, digest = path.split("/")
            if not ident.startswith("id-"):
                return self.problem(404, "not-found")
            col = ident.removeprefix("id-")
            n = server.number("original")
            with server.lock:
                found = [r for r in server.documents.get(col, []) if r[1] == source]
            known = {"one", *server.bindings.get(col, {}).get("known", ())}
            if (
                not found
                or found[0][2] != digest
                or query.removeprefix("index_version=") not in known
            ):
                return self.problem(404, "not-found")
            data = found[0][4]
            if n == server.faults["original"]:
                data = data[:-1] + b"!"
            status = 206 if n == server.faults["partial"] else 200
            self.reply(status, data, content="application/octet-stream", digest=digest)
        elif path.startswith("/v1/collections/") and path.endswith("/inference"):
            self.binding(path.split("/")[3])
        elif path.startswith("/v1/index-build-jobs/"):
            self.reply(200, server.jobs[path.split("/")[3]])
        elif path.endswith("/facts"):
            n = server.number("read")
            if n == server.faults["refused"]:
                return self.problem(503, "unavailable")
            if path.split("/")[3] not in server.facts:
                return self.problem(404, "not-found")
            asked = int(query.removeprefix("limit=") or 50)
            facts = server.facts[path.split("/")[3]][-asked:]
            if server.faults["old"]:
                # Every read gives the same old state: the first fact alone.
                facts = server.facts[path.split("/")[3]][:1]
            if n == server.faults["fact"]:
                facts = [*facts[:-1], dict(facts[-1], key="other1")]
            record = n != server.faults["read"]
            if n == server.faults["pending"]:
                record = "pending"
            self.reply(200, {"facts": facts}, record=record)
        elif path == "/v1/limits":
            with server.lock:
                busy, server.faults["limits"] = server.faults.get("limits"), False
            if busy:
                # The one reading that a test has marked is refused.
                return self.problem(503, "overloaded", record=None)
            limits = [{"name": "requests", "value": 1}]
            if server.faults["quota"]:
                # A tenant with a limit on stored bytes is told its own use,
                # which began at the value of the fault.
                with server.lock:
                    used = server.faults["quota"] + server.stored[self.bearer()]
                limits.append(
                    {"name": "quota.stored_bytes", "value": 1 << 40, "used": used}
                )
            self.reply(200, {"limits": limits})
        elif path == "/v1/reports/scale":
            scale = {"db_pool": {"max_connections": 4}, "replica_count": 1}
            if server.faults["search_servers"]:
                scale["search_servers"] = {"listed": 2}
            self.reply(200, dict(scale, admission=[]))
        elif path.split("/")[3:] and path.split("/")[3] in server.sessions:
            self.reply(200, server.sessions[path.split("/")[3]])
        else:
            self.problem(404, "not-found")

    def unopened(self):
        """Whether a search Server has yet to open the index that is asked for."""
        with self.server.lock:
            left = self.server.faults["not_open"]
            self.server.faults["not_open"] = max(0, left - 1)
        return left > 0

    def do_PUT(self):
        """The source of the learned vectors of a collection is named, or the
        engine of a collection is chosen."""
        server = self.server
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/v1/retrieval-rollout":
            col = body["scope_id"].removeprefix("id-")
            held = server.rollouts.get(body["scope_id"], {}).get("generation")
            if body.get("expected_generation") != held:
                return self.problem(409, "stale")
            lack = [
                f"{v}: no serving binding"
                for v in self.versions(col)
                if "serving" not in server.parts.get(v, {})
            ]
            if lack and body["serving"] == "datastore":
                return self.problem(400, "invalid-input", detail="; ".join(lack))
            row = {"serving": body["serving"], "generation": (held or 0) + 1}
            server.rollouts[body["scope_id"]] = row
            prewarmed = body["serving"] != "datastore" and body["prewarm_staged"]
            step = "prewarmed" if prewarmed else "switched"
            server.switched.append((step, col))
            return self.reply(200, row)
        col = self.path.split("/")[3]
        if (
            not self.path.endswith("/inference")
            or col in server.bindings
            or body["expected_revision"]
            or body["provider_config"] not in server.sources
        ):
            return self.problem(409, "inference-not-qualified")
        server.bindings[col] = {
            "collection_id": "id-" + col,
            "state": "bound",
            "revision": 1,
            "provider_config": body["provider_config"],
            "semantic_index_id": None,
            "semantic_chunks": 0,
            "semantic_vectors": 0,
            "prior_index_id": None,
            "active_index_id": "one",
            "known": [],
        }
        self.binding(col)

    def do_POST(self):
        server = self.server
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        path = self.path
        if path.endswith("/inference-probe"):
            fit = not server.faults["probe"]
            self.reply(200, {"passed": fit, "embed_dimensions": cap.DIMENSIONS})
        elif path.endswith("/promote"):
            index = path.split("/")[3]
            places = server.parts.get(index, {})
            if body["expected_staged_generation"] != places.get("staged"):
                return self.problem(400, "invalid-input")
            if self.unopened():
                said = "observed 0. Prewarm first (prewarm_staged=true), then promote"
                return self.problem(400, "invalid-input", detail=said)
            places["serving"] = places.pop("staged")
            server.switched.append(("promoted", index))
            self.reply(200, {})
        elif path == "/v1/index-build-jobs" and body["kind"] != "semantic":
            # Queued, and done when it is next asked for.
            if body["kind"] == "backfill":
                col = body["collection_id"].removeprefix("id-")
                for version in self.versions(col):
                    self.built(version)
            else:
                self.built(body["index_version_id"])
            with server.lock:
                name = f"parts-{len(server.jobs)}"
                done = {
                    "job_id": name,
                    "state": "succeeded",
                    "result": {"complete": True},
                }
                server.jobs[name] = done
            self.reply(200, {"job_id": name, "state": "pending"})
        elif path == "/v1/index-build-jobs":
            # A build beside the index in use, done when the call returns.
            col = body["collection_id"].removeprefix("id-")
            n = server.number("learned")
            held = server.bindings[col]
            with server.lock:
                chunks = 10 * len(server.documents[col])
            vectors = self.vectors(col, chunks) - (n == server.faults["vector"])
            made = f"learned-{n}"
            with server.lock:
                held.update(
                    semantic_index_id=made,
                    semantic_chunks=chunks,
                    semantic_vectors=vectors,
                )
            job = {
                "job_id": f"job-{n}",
                "state": "succeeded",
                "result": {
                    "index_version_id": made,
                    "chunks": chunks,
                    "vectors": vectors,
                    "complete": vectors == chunks,
                },
            }
            server.jobs[job["job_id"]] = job
            self.reply(200, job)
        elif path.endswith(("/inference/enroll", "/inference/rollback")):
            col, step = path.split("/")[3], path.split("/")[5]
            held = server.bindings[col]
            made = held["semantic_index_id"]
            if (
                step == "enroll"
                and "id-" + col in server.rollouts
                and "serving" not in server.parts.get(made, {})
            ):
                return self.problem(400, "invalid-input")
            if step == "enroll" and "id-" + col in server.rollouts and self.unopened():
                said = "0 of 1 live search Servers have it; try again in a minute"
                return self.problem(400, "invalid-input", detail=said)
            if step == "enroll":
                server.switched.append(("enrolled", made))
            with server.lock:
                # Into use only from the index without learned vectors, and
                # back only from the one with them.
                fits = body["expected_revision"] == held["revision"] and (
                    held["state"] == "enrolled"
                ) == (step == "rollback")
                if fits and step == "enroll":
                    held.update(
                        state="enrolled",
                        prior_index_id="one",
                        active_index_id=held["semantic_index_id"],
                    )
                    held["known"].append(held["semantic_index_id"])
                elif fits:
                    held.update(state="bound", active_index_id="one")
                held["revision"] += fits
            if not fits:
                return self.problem(409, "inference-not-qualified")
            self.binding(col)
        elif path == "/v1/ingest":
            data = base64.b64decode(body["content_base64"])
            with server.lock:
                server.uploads += 1
                refused = server.uploads == server.faults["upload"]
            if refused:
                # Read whole and then refused: nothing of it is kept.
                return self.problem(503, "overloaded", record=None)
            col, name = body["filename"].split("/")
            number = int(name.split(".")[0])
            source = f"source-{number}"
            if body["media_type"] == cap.DOCX:
                # As the Server does: the paragraphs of word/document.xml.
                part = zipfile.ZipFile(io.BytesIO(data)).read("word/document.xml")
                text = re.search("<w:t>(.*?)</w:t>", part.decode())[1]
            else:
                text = data.split(b"\n\n")[0].decode()
            row = (number, source, body["sha256"], text, data, name)
            with server.lock:
                server.documents.setdefault(col, []).append(row)
                server.stored[self.bearer()] += len(data)
            self.reply(
                200, {"bound_to": [col], "sha256": body["sha256"], "source_id": source}
            )
        elif path == cap.SEARCH:
            n = server.number("search")
            if server.faults["search"] and n % server.faults["search"] == 0:
                with server.lock:
                    server.refused += 1
                # Refused before the record: without a request ID by an older
                # Server, with one and still without a record by a newer one.
                # A record with another status is a wrong record.
                ids = server.faults["ids"]
                if ids == "other":
                    return self.reply(
                        503,
                        {"type": PROBLEM + "overloaded", "status": 503},
                        content="application/problem+json",
                        noted=200,
                    )
                return self.problem(503, "overloaded", record=False if ids else None)
            if body["collection"] not in server.documents:
                return self.problem(404, "not-found")
            server.asked.append((body["collection"], body["query"]))
            hit, envelope = self.passage(body["collection"], body["query"])
            # The nth search in a collection with learned vectors is answered
            # from its earlier index.
            if (
                envelope["index_version"] != "one"
                and server.number("taught") == server.faults["earlier"]
            ):
                envelope["index_version"] = "one"
            hits = [hit]
            # A collection with learned vectors has two passages to score.
            col = body["collection"]
            enrolled = server.bindings.get(col, {}).get("state") == "enrolled"
            if enrolled and not server.faults["one_hit"]:
                hits.append(dict(hit, chunk_id=hit["chunk_id"] + "-b"))
                envelope["chunk_ids"].append(hits[1]["chunk_id"])
            answer = {"hits": hits, "envelope": envelope}
            if body.get("disclose_execution"):
                engine = "postgresql"
                serving = server.rollouts.get("id-" + col, {}).get("serving")
                with server.lock:
                    server.disclosed += 1
                    nth = server.disclosed
                if nth != server.faults["postgres"]:
                    engine = serving or engine
                answer["execution"] = {"version": 1, "engine": engine}
            self.reply(200, answer)
        elif path == "/v1/access-tokens":
            with server.lock:
                n = len(server.log)
            self.reply(200, {"token": f"token-{n}", "jti": f"jti-{n}"})
        elif path == "/v1/evidence":
            data = base64.b64decode(body["bytes_base64"])
            with server.lock:
                made = f"evidence-{len(server.tables)}"
                server.tables[made] = (body["manifest"]["artifact_hash"], data)
            self.reply(201, {"state": "committed", "evidence_id": made})
        elif path == cap.COMPUTE:
            # What a Server refuses before the tool's record has a request
            # ID and no record.
            offer = server.faults["offer"]
            if offer == "endpoint":
                return self.reply(404, b"", record=False, content="text/plain")
            if offer == "set":
                return self.problem(404, "mcp-set-unavailable", record=False)
            if offer == "switch":
                refusal = {"type": PROBLEM + "mcp-tool-unavailable", "status": 403}
                return self.tool(refusal, record=False)
            asked = body["params"]["arguments"]
            if offer == "evidence":
                return self.tool({"type": PROBLEM + "not-found", "status": 404})
            digest, data = server.tables[asked["evidence_id"]]
            if asked["mode"] == "describe":
                return self.tool({"artifact_hash": digest})
            n = server.number("compute")
            if n == server.faults["busy"]:
                # Refused by the queue, after the record was begun.
                refusal = {"type": PROBLEM + "overloaded", "status": 503}
                return self.tool(refusal, noted=server.faults["record"])
            if n == server.faults["odd"][0]:
                return self.odd(server.faults["odd"][1])
            rows = data.decode().splitlines()[1:]
            ready = sum(row.endswith('"ready"') for row in rows)
            ready += n == server.faults["compute"]
            self.tool(
                number=server.faults["reply"][1]
                if n == server.faults["reply"][0]
                else 1,
                content={
                    "derived": True,
                    "rows": len(rows),
                    "result": ready,
                    "evidence_id": asked["evidence_id"],
                    "artifact_hash": asked["artifact_hash"],
                    "program_sha256": "sha256:" + cap.sha(asked["program"].encode()),
                    "result_sha256": "sha256:" + cap.sha(str(ready).encode()),
                },
            )
        elif path == "/v1/providers":
            with server.lock:
                if body["spec"]["provider"] == "openai-compatible":
                    name = body["metadata"]["name"]
                    server.sources[name] = body["spec"]["endpoint"]
                else:
                    server.providers.append(body["spec"]["endpoint"])
            self.reply(200, {})
        elif path == "/v1/versions":
            with server.lock:
                server.versions += 1
                if server.versions == server.faults["version"]:
                    # The lineage that the call before it made, once more.
                    version = f"v{len(server.facts) - 1}"
                else:
                    version = f"v{len(server.facts)}"
                    server.facts[version] = []
            self.reply(200, {"version_id": version})
        elif path.endswith("/claims"):
            n = 0
            if not body["key"].startswith("k"):
                n = server.number("append")
                if n == server.faults["append"]:
                    return self.problem(500, "storage")
            with server.lock:
                server.reads[server.faults["reads_as"]] += 1
                server.fills += body["key"].startswith("k")
                kept = body["key"] != server.faults["lost"]
                facts = server.facts[path.split("/")[3]]
                claim = dict(
                    body,
                    id=f"{path}/{len(facts)}",
                    version_id=path.split("/")[3],
                    seq=len(facts) + 1,
                    status="accepted",
                    provenance="witnessed",
                )
                # A fact that is acknowledged and not kept: the next one
                # of its lineage gets its sequence number again.
                if n and n == server.faults["vanished"]:
                    # Acknowledged, and gone as a lost machine would leave it:
                    # no later read holds it.
                    kept = False
                    claim["seq"] += 1000
                if (
                    kept
                    or not body["key"].startswith("k")
                    and n != server.faults["vanished"]
                ):
                    facts.append(claim)
                if body["key"] == server.faults["added"]:
                    # A fact above it that no writer of the build sent.
                    facts.append(dict(claim, key="stray", seq=len(facts) + 1))
            self.reply(200, {"claim": claim})
        elif path.startswith("/v1/runbooks/"):
            name = path.split("/")[3]
            with server.lock:
                session = f"s{len(server.runbooks)}"
                server.runbooks[session] = name.removesuffix("@1")
                server.sessions[session] = {
                    "session_id": session,
                    "uid": self.headers["X-Munarium-Uid"],
                    "runbook_ref": name,
                    "access_level": 0,
                    "compartments": [],
                    "state": "open",
                    "created_at": "2027-01-01T00:00:00Z",
                    "turns": [],
                }
            made = {"session_id": session, "runbook_ref": name}
            self.reply(200, dict(made, permitted_collections=[]))
        elif path.endswith("/close"):
            with server.lock:
                row = server.sessions[path.split("/")[3]]
                row["state"] = "closed"
            self.reply(200, row)
        elif path.endswith("/turns"):
            session = path.split("/")[3]
            server.asked.append((None, body["query"]))
            n = server.number("turn")
            with server.lock:
                row = server.sessions[session]
                row["turns"].append({"ordinal": len(row["turns"]) + 1})
                ordinal = len(row["turns"])
            if row["state"] != "open":
                return self.problem(409, "session-closed")
            cols = server.public[server.runbooks[session]]
            if n == server.faults["runbook"]:
                # The collections of another runbook of the tenant.
                mine = server.runbooks[session]
                cols = next(v for k, v in sorted(server.public.items()) if k != mine)
            found = [(col, *self.passage(col)) for col in cols]
            result = {
                "session_id": "another" if n == server.faults["turn"] else session,
                "ordinal": ordinal,
                "collections_searched": cols,
                "skipped": [],
                "envelopes": [{"collection": c, "envelope": e} for c, _, e in found],
                "hits": [dict(h, collection=c) for c, h, _ in found],
            }
            if body["complete"]:
                result["completion"] = {"text": server.answer, "model": "orchard"}
            # Both stages of every collection whose learned vectors are in
            # use. The scores of one with too few passages among the first
            # are not applicable; a stage that is left out is a fault.
            stages = []
            for col, _, envelope in found:
                if not envelope["provider_fingerprint"].startswith("endpoint/"):
                    continue
                stage = {"collection": col, "applied": True, "state": "ready"}
                stages.append(dict(stage, stage="embedding"))
                if n == server.faults["few"]:
                    stage.update(
                        applied=False,
                        state="not_applicable",
                        reason="too_few_candidates",
                    )
                if n != server.faults["unscored"]:
                    stages.append(dict(stage, stage="reranking"))
            if stages:
                result["execution"] = {"version": 1, "stages": stages}
            self.reply(200, result)
        else:
            self.problem(404, "not-found")


class Shelf:
    """Two lineages in memory, answered the way the fact routes answer."""

    rw = ("rw", "writer", 0)

    def __init__(self):
        self.rows = {"a": [], "b": []}
        self.answer = lambda lineage: self.rows[lineage][-50:]

    def write(self, lineage, key):
        rows = self.rows[lineage]
        claim = {
            "claim_type": "fact",
            "subject": "orchard",
            "key": key,
            "value": "cedar",
            "version_id": lineage,
            "seq": len(rows) + 1,
            "status": "accepted",
        }
        rows.append(claim)
        return claim

    def call(self, actor, path, body=None):
        lineage = path.split("/")[3]
        if body is None:
            return {"facts": self.answer(lineage)}
        return {"claim": self.write(lineage, body["key"])}


def small(seconds, peak_seconds, tenants=1, variant=None, document=None, **shape):
    """level-small with its rates kept and a fixture of a few rows. `document`
    is another rate of ingested documents, taken from the fact reads. The
    level states documents of 4,000 bytes here, the smallest that hold ten
    passages; `shape` gives a run another size of document or turn."""
    doc = json.loads(cap.FILE.read_bytes())
    row = doc["levels"]["level-small"]
    if document:
        row["mix"]["fact_read"] -= document - row["mix"]["document"]
        row["mix"]["document"] = document
    row.update(
        tenants=tenants,
        users=4 * tenants,
        collections=3 * tenants,
        documents=3 * tenants,
        chunks=30 * tenants,
        lineages=2 * tenants,
        facts=16,
        largest_lineage=10,
        largest_collection=10,
        hot_tenant_percent=100 if tenants == 1 else 60,
        document_kb=4,
        vector_collections=tenants,
    )
    return cap.load_level(
        "level-small",
        json.dumps(doc),
        seconds=seconds,
        peak_seconds=peak_seconds,
        variant=variant,
        **shape,
    )


@contextlib.contextmanager
def serving(**faults):
    with StandIn(**faults) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


class Run:
    """One short run of a level case against the stand-in, with its receipt."""

    def __init__(
        self,
        case,
        settings=None,
        named=True,
        documents=1,
        server=None,
        fixture=None,
        port=None,
        loss=None,
        **faults,
    ):
        """`server` is a stand-in that outlives the run and `fixture` the file
        of a built fixture: the run builds it, or uses what the file names.
        `port` is another port for the runner's own stand-in."""
        self.levels = []
        self.port = port
        self.loss = loss
        self.documents = documents
        self.named_tenants = named
        self.settings = settings
        self.fixture = fixture
        outer = self

        class Watched(cap.Level):
            patience = 0

            def __init__(self, *args):
                super().__init__(*args)
                outer.levels.append(self)

        with contextlib.ExitStack() as stack:
            self.server = server or stack.enter_context(serving(**faults))
            stack.enter_context(patch.object(cap, "Level", Watched))
            path = Path(stack.enter_context(tempfile.TemporaryDirectory())) / "receipt"
            self.exit = cap.record(path, case, None, runner=self.drive)
            self.receipt = json.loads(path.read_bytes())

    def drive(self, case, args, data):
        origin = cap.target(f"http://127.0.0.1:{self.server.server_port}", None)
        pairs = [{"rw": f"rw{i}", "mgmt": f"mgmt{i}"} for i in range(case["tenants"])]
        self.client = client = cap.Client(origin, pairs)
        store = self.fixture and cap.Built(self.fixture, case)
        # The stand-in of the runner, at the port of the run that built the
        # fixture unless the test names another.
        port = self.port
        if port is None and store and store.saved and store.saved["vectors"]:
            port = int(store.saved["vectors"]["endpoint"].rsplit(":", 1)[1])
        with contextlib.ExitStack() as stack:
            stack.enter_context(contextlib.closing(client))
            fixture = stack.enter_context(cap.stand_in(("127.0.0.1", port or 0)))
            self.server.answer = fixture.answer
            self.endpoint = cap.endpoint(fixture)
            tenants = []
            if store and store.saved:
                tenants = cap.reuse(case, pairs, client, fixture, data, store)
                for i, tenant in enumerate(tenants):
                    tenant.name = f"tenant{i}"
                    self.runbooks(tenant)
                return cap.level_scenarios(
                    case,
                    tenants,
                    None,
                    fixture,
                    data,
                    client,
                    store=store,
                    servers=[origin],
                )
            plan = cap.arranged(case)
            # Which document of a build belongs to each collection.
            built = {plan.place(n): n for n in range(case["documents"])}
            for i in range(case["tenants"]):
                cols = [f"t{i}c{j}" for j in range(plan.cols[i])]
                tenant = cap.Tenant(
                    client.call,
                    (f"rw{i}", "writer", i),
                    (f"mgmt{i}", "manager", i),
                    cols,
                    [(f"token{i}{k}", f"user{i}{k}", i) for k in range(4)],
                    case["seed"],
                )
                if self.named_tenants:
                    tenant.name = f"tenant{i}"
                tenant.kb = case["document_kb"]
                tenant.split(case["turn_collections"])
                tenant.learned = [cols[j] for j in plan.learned_of(i)]
                if self.settings is None:
                    row = cap.installed(case, client, tenant)
                    data.setdefault("settings", []).append(row)
                for j, col in enumerate(cols):
                    # With a file the numbers are the ones of a build.
                    at = plan.starts[i] + j
                    tenant.ingest(col, built[at] if self.fixture else at)
                    for d in range(1, self.documents):
                        tenant.ingest(col, 1000 + 100 * i + 10 * j + d)
                self.runbooks(tenant)
                tenants.append(tenant)
            data["fixture"] = {"largest_collection": 10}
            if any(t.learned for t in tenants):
                data["fixture"]["vectors"] = cap.teach(case, client, tenants, fixture)
            data.update(prefix="orchard", verified_chunks=case["chunks"])
            if self.settings is not None:
                data["settings"] = self.settings
            cap.loaded(data, client, tenants)
            cap.level_scenarios(
                case,
                tenants,
                None,
                fixture,
                data,
                client,
                store=store or None,
                servers=[origin],
                loss=self.loss,
            )

    def runbooks(self, tenant):
        # What a turn of each runbook searches at the stand-in.
        for group in tenant.groups:
            self.server.public[group[0]] = [c for c in group if c != tenant.cols[-1]]

    def rows(self, **where):
        return [
            r
            for r in self.receipt["raw"]
            if all(r.get(k) == v for k, v in where.items())
        ]

    def named(self, **where):
        return [
            e
            for e in self.receipt["level"]["not_reached"]
            if all(e.get(k) == v for k, v in where.items())
        ]


def written(server, path):
    return [p for p, _ in server.log.values() if p == path]


def sketch(case):
    """What a build of the smallest case with one tenant hands to the file."""
    cols = ["c0", "c1", "c2"]
    sources = {
        f"{col}/{n}.docx": (
            f"source-{n}",
            cap.sha(cap.document(case["seed"], n, case["document_kb"])),
        )
        for n, col in enumerate(cols)
    }
    books = []
    for size in cap.lineage_sizes(case):
        book = cap.Level.book()
        book.update(
            keys={seq: f"k{seq - 1}" for seq in range(1, size + 1)},
            order=list(range(1, size + 1)),
            count=size,
            top=size,
        )
        books.append(book)
    learned = [cols[j] for j in cap.arranged(case).learned_of(0)]
    tenant = types.SimpleNamespace(
        cols=cols, sources=sources, learned=learned, guard=threading.Lock()
    )
    level = types.SimpleNamespace(
        tenants=[tenant],
        lineages=[[f"v{n}" for n in range(len(books))]],
        books=[books],
    )
    data = {
        "prefix": "orchard",
        "verified_chunks": 30,
        "facts_loaded": 16,
        "fixture": {
            "largest_collection": 10,
            "largest_lineage": 10,
            "writers": 1,
            "vectors": {
                "source": cap.STAND_IN,
                "endpoint": "http://127.0.0.1:9",
                "dimensions": cap.DIMENSIONS,
                "collections": len(cap.arranged(case).learned),
                "passages": 10,
                "build_ms": 1,
                "spaces": {col: "sem-orchard" for col in learned},
            },
        },
        "started_utc": "2027-01-01T00:00:00Z",
    }
    return level, data


class Topics(unittest.TestCase):
    def test_only_a_collection_that_gets_the_graph_has_vectors_of_topics(self):
        kinds = {name: cap.topics_of(cap.load_level(name)) for name in cap.LEVELS}
        self.assertEqual(
            kinds,
            {
                "level-small": 0,
                "level-medium": 0,
                "level-large": 0,
                "level-xl": cap.TOPICS,
            },
        )

        def vector(text, topics):
            values = json.loads(cap.learned_vector(text, topics))
            size = sum(v * v for v in values) ** 0.5
            return [v / size for v in values]

        # Two topics: a pair of one topic is near, another pair is not.
        held = [vector(f"passage {i}", 2) for i in range(8)]
        cosines = [
            sum(x * y for x, y in zip(a, b))
            for i, a in enumerate(held)
            for b in held[i + 1 :]
        ]
        near = [c for c in cosines if c > 0.5]
        self.assertTrue(near and len(near) < len(cosines))
        self.assertTrue(all(c > 0.65 for c in near))
        self.assertTrue(all(abs(c) < 0.2 for c in cosines if c not in near))


class Parts(unittest.TestCase):
    """An installation that serves from index parts: the fixture switches
    every collection to them, and only they may answer."""

    def test_every_collection_is_switched_and_the_new_index_gets_parts_first(self):
        case = dict(small(4, 2), parts=2)
        with serving() as server, tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / "fixture.json"
            first = Run(case, server=server, fixture=file)
            receipt = first.receipt
            self.assertEqual((first.exit, receipt["state"]), (0, "complete"))
            said = receipt["parts"]
            collections = len(server.documents)
            self.assertEqual(
                (
                    said["builds_at_once"],
                    said["collections"],
                    said["built_in_this_run"],
                    said["checked_collections"],
                ),
                (2, collections, collections, collections - 1),
            )
            self.assertEqual(
                {row["serving"] for row in server.rollouts.values()}, {"datastore"}
            )
            self.assertEqual(len(server.rollouts), collections)
            # The build in the window: the new index has parts in the serving
            # place before it is put into use.
            new = server.bindings["t0c1"]["active_index_id"]
            self.assertLess(
                server.switched.index(("promoted", new)),
                server.switched.index(("enrolled", new)),
            )
            self.assertGreaterEqual(receipt["vectors"]["renewed"]["parts_ms"], 0)
            for phase in ("sustained", "peak"):
                self.assertEqual(
                    receipt["phases"][phase]["searches_answered_by"],
                    {"datastore": len(first.rows(kind="search", phase=phase))},
                )
            # A later run on the same fixture finds them switched.
            second = Run(case, server=server, fixture=file)
            self.assertEqual((second.exit, second.receipt["state"]), (0, "complete"))
            self.assertEqual(second.receipt["parts"]["built_in_this_run"], 0)

    def test_a_collection_that_parts_do_not_answer_ends_the_run(self):
        run = Run(dict(small(4, 2), parts=1), postgres_answer=1)
        self.assertEqual(
            (run.receipt["state"], run.receipt["failure"]), ("failed", "parts")
        )
        # Before the windows: nothing of the mix was sent.
        self.assertEqual(run.receipt["raw"], [])

    def test_learned_vectors_in_parts_are_refused_beside_search_servers(self):
        run = Run(dict(small(4, 2), parts=1), search_servers=1)
        self.assertEqual(run.receipt["failure"], cap.SEARCH_SERVERS)
        # Nothing was ingested, and so nothing built.
        self.assertFalse(any(run.server.documents.values()))
        self.assertEqual((run.server.bindings, run.server.rollouts), ({}, {}))

    def test_an_index_that_is_not_open_yet_is_asked_for_again(self):
        case = dict(small(4, 2), parts=2)
        with (
            patch.object(cap.Tenant, "recheck", 0),
            serving(not_open=3) as server,
        ):
            run = Run(case, server=server)
            self.assertEqual((run.exit, run.receipt["state"]), (0, "complete"))
            self.assertEqual(server.faults["not_open"], 0)
            # Each collection is prewarmed before it is switched.
            for col in server.documents:
                steps = [what for what, name in server.switched if name == col]
                self.assertEqual(steps[:2], ["prewarmed", "switched"])

    def test_the_build_in_the_window_leaves_the_audit_records_to_the_mix(self):
        threads, real = [], cap.Client.drain

        def drain(client, *args, **kwargs):
            threads.append(type(threading.current_thread()))
            return real(client, *args, **kwargs)

        with patch.object(cap.Client, "drain", drain):
            run = Run(dict(small(4, 2), parts=1))
        self.assertEqual((run.exit, run.receipt["state"]), (0, "complete"))
        self.assertIn("parts_ms", run.receipt["vectors"]["renewed"])
        self.assertNotIn(cap.Renewal, threads)

    def test_a_fixture_keeps_to_the_vectors_that_built_it(self):
        case = small(4, 2)
        with serving() as server, tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / "fixture.json"
            first = Run(case, server=server, fixture=file)
            self.assertEqual(first.exit, 0)
            saved = json.loads(file.read_bytes())
            self.assertEqual(saved["vectors"]["kind"], "random directions")
            with patch.object(cap, "GRAPH_FROM", 1):
                second = Run(case, server=server, fixture=file)
            self.assertEqual(second.receipt["failure"], cap.OTHER_VECTORS)


class Reuse(unittest.TestCase):
    def test_a_built_fixture_is_used_again(self):
        case = small(3, 1, document=1000)
        with serving() as server, tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / "fixture.json"
            first = Run(case, server=server, fixture=file)
            self.assertEqual((first.exit, first.receipt["state"]), (0, "complete"))
            built = first.receipt["fixture"]
            self.assertEqual(
                (built["reused"], built["runs_before"], built["documents_before"]),
                (False, 0, 0),
            )
            saved = json.loads(file.read_bytes())
            # The documents of the two windows, and the one of the build in
            # the sustained window.
            sent = 1 + sum(
                cap.planned(case, p)[0]["document"] for p in ("sustained", "peak")
            )
            self.assertGreater(sent, 1)
            self.assertEqual(
                (saved["runs"], saved["next_document"]), (0, case["documents"] + sent)
            )
            self.assertNotIn("rw0", file.read_text())
            # After its windows the file holds what the run knows of each
            # lineage: the facts of the build and its own appends.
            held = {p["id"]: p for p in saved["tenants"][0]["lineages"]}
            self.assertEqual(
                {k: (p["count"], p["top"]) for k, p in held.items()},
                {k: (len(f), f[-1]["seq"]) for k, f in server.facts.items()},
            )
            self.assertGreater(sum(p["count"] for p in held.values()), case["facts"])
            lineages = len(server.facts)
            facts = sum(map(len, server.facts.values()))
            ingested = sum(map(len, server.documents.values()))

            # The second run builds nothing: no lineage, no document of the
            # fixture, and it sets its own stand-in as the provider.
            second = Run(
                small(3, 1, variant="hot-lineage", document=1000),
                server=server,
                fixture=file,
            )
            receipt = second.receipt
            self.assertEqual((second.exit, receipt["state"]), (0, "complete"))
            self.assertEqual(
                receipt["fixture"],
                dict(
                    built,
                    reused=True,
                    runs_before=1,
                    documents_before=sent,
                    facts_read_again=facts,
                    # The layout as the file and the Server show it.
                    collections_of_tenants=[3],
                    vector_collections_of_tenants=[1],
                    vector_passages=[10, 10],
                ),
            )
            tool = hashlib.sha256(
                Path(cap.__file__).read_bytes().replace(b"\r\n", b"\n")
            )
            self.assertEqual(receipt["tool_sha256"], tool.hexdigest())
            self.assertEqual(len(second.named(what="fixture")), 2)
            self.assertEqual(len(server.facts), lineages)
            self.assertEqual(server.providers, [second.endpoint])
            numbers = [r[0] for rows in server.documents.values() for r in rows]
            self.assertEqual(len(numbers), ingested + sent)
            self.assertEqual(len(numbers), len(set(numbers)))
            # Its appends have keys of their own, and its fact reads were
            # compared with what the file held and what it added.
            keys = [[f["key"] for f in facts] for facts in server.facts.values()]
            for of_one in keys:
                self.assertEqual(len(of_one), len(set(of_one)))
            self.assertTrue(
                any(k.startswith("r1.sustained") for of_one in keys for k in of_one)
            )
            self.assertTrue(second.rows(kind="fact_read", outcome="completed"))
            self.assertFalse([r for r in receipt["raw"] if "rule" in r])
            saved = json.loads(file.read_bytes())
            self.assertEqual(
                (saved["runs"], saved["next_document"]),
                (1, case["documents"] + 2 * sent),
            )
            self.assertEqual(
                sum(p["count"] for p in saved["tenants"][0]["lineages"]),
                sum(map(len, server.facts.values())),
            )

    def test_a_fixture_that_does_not_fit_changes_nothing(self):
        with serving() as server, tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / "fixture.json"
            Run(small(3, 1, tenants=2), server=server, fixture=file)
            whole = file.read_bytes()
            before = len(server.log)
            other = Run(small(3, 1), server=server, fixture=file)
            self.assertEqual((other.exit, other.receipt["failure"]), (1, "fixture"))
            self.assertEqual(len(server.log), before)
            # A Server that holds nothing of what the file names gets no
            # provider and issues no token.
            with serving() as empty:
                run = Run(small(3, 1, tenants=2), server=empty, fixture=file)
                self.assertEqual((run.exit, run.receipt["failure"]), (1, "fixture"))
                self.assertFalse(run.receipt["raw"])
                self.assertFalse(empty.providers)
                self.assertFalse(written(empty, "/v1/access-tokens"))
            # Neither does one that lacks the last lineage of the last tenant,
            # or that answers every read of facts with an old state.
            grants = len(written(server, "/v1/access-tokens"))
            last = json.loads(whole)["tenants"][1]["lineages"][-1]["id"]
            gone = server.facts.pop(last)
            run = Run(small(3, 1, tenants=2), server=server, fixture=file)
            self.assertEqual((run.exit, run.receipt["failure"]), (1, "fixture"))
            server.facts[last] = gone
            server.faults["old"] = True
            run = Run(small(3, 1, tenants=2), server=server, fixture=file)
            self.assertEqual((run.exit, run.receipt["failure"]), (1, "fixture"))
            server.faults["old"] = False
            self.assertFalse(server.providers)
            self.assertEqual(len(written(server, "/v1/access-tokens")), grants)
            self.assertEqual(file.read_bytes(), whole)
            # The file fits again, and a file whose documents were changed
            # is refused before any request.
            run = Run(small(3, 1, tenants=2), server=server, fixture=file)
            self.assertEqual((run.exit, run.receipt["state"]), (0, "complete"))
            self.assertEqual(len(server.providers), 2)
            saved = json.loads(file.read_bytes())
            saved["tenants"][0]["collections"][0]["documents"][0][1] = "source-9"
            file.write_bytes(cap.canonical(saved))
            before = len(server.log)
            run = Run(small(3, 1, tenants=2), server=server, fixture=file)
            self.assertEqual((run.exit, run.receipt["failure"]), (1, "fixture"))
            self.assertEqual(len(server.log), before)

    def test_the_file_is_whole_or_refused_without_the_server(self):
        case = small(3, 1)

        def changed(change, sealed=True):
            with tempfile.TemporaryDirectory() as folder:
                store = cap.Built(Path(folder) / "fixture.json", case)
                store.save(case, sketch(case)[1], sketch(case)[0])
                # As saved, before any run has taken numbers, it is read.
                cap.Built(store.path, case).reserve(case, sketch(case)[0])
                saved = json.loads(store.path.read_bytes())
                change(saved)
                if sealed:
                    saved["sha256"] = cap.Built.seal(saved)
                store.path.write_bytes(cap.canonical(saved))
                return cap.Built(store.path, case).saved

        self.assertEqual(changed(lambda saved: None)["runs"], 0)

        def lineages(saved):
            return saved["tenants"][0]["lineages"]

        def manifest(saved):
            digest = hashlib.sha256()
            for i, held in enumerate(saved["tenants"]):
                for j, col in enumerate(held["collections"]):
                    for row in col["documents"]:
                        digest.update(cap.Built.line(i, j, *row))
            return digest.hexdigest()

        def foreign(saved):
            saved["tenants"][0]["collections"][2]["documents"][0][2] = "0" * 64
            saved["documents_sha256"] = manifest(saved)

        # The digest of the documents is made here as the file makes it, so
        # the file below agrees with itself and fails on its first document.
        same = changed(lambda saved: saved.update(documents_sha256=manifest(saved)))
        self.assertEqual(same["runs"], 0)

        def moved(saved):
            held = saved["tenants"][0]["collections"]
            held[1]["documents"], held[2]["documents"] = (
                held[2]["documents"],
                held[1]["documents"],
            )
            # The first document of each is the generated one all the same.
            saved["documents_sha256"] = manifest(saved)

        # A file of an earlier form of the tool has another layout. It is
        # refused under its own name, whatever else it holds.
        for form in (4, 3, 2, 1):
            with self.assertRaises(cap.Broken) as caught:
                changed(lambda saved, form=form: saved.update(schema=form))
            self.assertEqual(str(caught.exception), "fixture of an older layout")

        for sealed, change in (
            # Anything changed by hand, here what the runs have taken.
            (False, lambda saved: saved.update(runs=5)),
            # A document in another collection than a build gives it, in a
            # file that agrees with itself,
            (True, moved),
            # a form of the file that no form of this tool wrote,
            (True, lambda saved: saved.update(schema=6)),
            (True, lambda saved: saved.update(schema=0)),
            (True, lambda saved: saved.update(schema=-3)),
            (True, lambda saved: saved.update(schema=5.0)),
            (True, lambda saved: saved.update(schema=True)),
            # With the digest made anew: one lineage named twice,
            (
                True,
                lambda saved: lineages(saved)[1].update(id=lineages(saved)[0]["id"]),
            ),
            # fewer facts than the build wrote, no newest facts,
            (True, lambda saved: lineages(saved)[0].update(count=9)),
            (True, lambda saved: lineages(saved)[0].update(tail=[], top=0)),
            # numbers of the build taken again, runs that were never made,
            (True, lambda saved: saved.update(next_document=case["documents"] - 1)),
            (True, lambda saved: saved.update(runs=-2)),
            (True, lambda saved: saved.update(runs=-1, next_document=9)),
            # a document named twice, and a part that is not there.
            (
                True,
                lambda saved: saved["tenants"][0]["collections"][1].update(
                    documents=saved["tenants"][0]["collections"][0]["documents"]
                ),
            ),
            (True, lambda saved: saved["tenants"][0].pop("lineages")),
            # a first document that the runner does not generate, in a file
            # that agrees with itself in everything else.
            (True, foreign),
            (True, lambda saved: saved.pop("built")),
            # and a build that does not name its writers.
            (True, lambda saved: saved["built"].pop("writers")),
        ):
            with self.assertRaises(cap.Broken) as caught:
                changed(change, sealed)
            self.assertEqual(str(caught.exception), "fixture")

    def test_each_run_takes_its_numbers_before_it_sends(self):
        # One document in each window.
        case = small(10, 5)
        step = sum(cap.planned(case, p)[0]["document"] for p in ("sustained", "peak"))
        self.assertEqual(step, 2)
        # Each run takes one number more, for the build in its window.
        with tempfile.TemporaryDirectory() as folder:
            store = cap.Built(Path(folder) / "fixture.json", case)
            level, data = sketch(case)
            store.save(case, data, level)
            # A file of this name beside the fixture is not the tool's.
            beside = Path(folder) / "fixture.json.next"
            beside.write_bytes(b"kept")
            taken = []
            for run in range(3):
                # Each run reads the file anew, as a new process does.
                store = cap.Built(store.path, case)
                note = store.reserve(case, level)
                taken.append((note["runs_before"], next(level.numbers), level.mark))
            self.assertEqual(taken, [(0, 3, ""), (1, 6, "r1."), (2, 9, "r2.")])
            # A reservation that cannot be written leaves the one before.
            whole = store.path.read_bytes()
            with (
                patch.object(cap.os, "replace", side_effect=OSError),
                self.assertRaises(OSError),
            ):
                cap.Built(store.path, case).reserve(case, level)
            self.assertEqual(store.path.read_bytes(), whole)
            self.assertEqual(beside.read_bytes(), b"kept")
            self.assertEqual(
                sorted(os.listdir(folder)), ["fixture.json", "fixture.json.next"]
            )

    def test_the_newest_facts_agree_with_what_the_file_holds(self):
        def row(seq, key=None):
            return {
                "version_id": "v0",
                "status": "accepted",
                "claim_type": "fact",
                "subject": "orchard",
                "value": "cedar",
                "seq": seq,
                "key": key or f"k{seq}",
            }

        def known(rows, proof):
            t = types.SimpleNamespace(rw=None, call=lambda actor, path: {"facts": rows})
            return cap.Level.known(t, proof)

        # 60 facts were acknowledged, and the file holds the newest 50.
        proof = {
            "id": "v0",
            "count": 60,
            "top": 60,
            "tail": [[seq, f"k{seq}"] for seq in range(11, 61)],
            "open": ["r1.peak0"],
        }
        book = known([row(seq) for seq in range(11, 61)], proof)
        self.assertEqual((book["count"], book["top"], len(book["keys"])), (60, 60, 50))
        # A run that ended early left two facts more.
        book = known([row(seq) for seq in range(13, 63)], proof)
        self.assertEqual((book["count"], book["top"]), (62, 62))
        self.assertEqual(book["keys"][62], "k62")
        # A write without a reply has arrived below the highest known fact.
        holed = dict(proof, tail=[[s, f"k{s}"] for s in range(10, 61) if s != 30])
        rows = [row(s, "r1.peak0" if s == 30 else None) for s in range(11, 61)]
        book = known(rows, holed)
        self.assertEqual((book["count"], book["begun"]), (61, set()))
        for rows in (
            # The oldest fact alone, and an old state of 50 facts.
            [row(1)],
            [row(seq) for seq in range(1, 51)],
            # A fact of the file under another key, one left out, one that
            # nothing accounts for, a key twice.
            [row(seq, "other" if seq == 40 else None) for seq in range(11, 61)],
            [row(seq) for seq in range(11, 62) if seq != 30],
            [row(seq) for seq in range(10, 60)] + [row(61)],
            [row(seq) for seq in range(12, 61)] + [row(61, "k60")],
        ):
            with self.assertRaises(cap.Broken) as caught:
                known(rows, proof)
            self.assertEqual(str(caught.exception), "fixture")


class Sizes(unittest.TestCase):
    """The size of a document and the collections of a turn."""

    def test_a_document_is_a_word_file_of_the_stated_size(self):
        blob = cap.document(7, 5, 500)
        self.assertEqual(len(blob), 500_000)
        self.assertEqual(blob, cap.document(7, 5, 500))
        self.assertNotEqual(blob[-400_000:], cap.document(7, 6, 500)[-400_000:])
        archive = zipfile.ZipFile(io.BytesIO(blob))
        self.assertEqual({i.compress_type for i in archive.infolist()}, {0})
        body = archive.read("word/document.xml").decode()
        self.assertEqual(re.findall("<w:t>(.*?)</w:t>", body), cap.passages(7, 5))
        # The filler is not shortened by compression on the way or at rest.
        self.assertGreater(len(zlib.compress(blob, 9)), 490_000)
        # The plain document of the older cases is what it was.
        self.assertEqual(cap.document(7, 5).count(b"\n\n"), 9)
        self.assertEqual(
            cap.sha(cap.document(7, 5)),
            "1d4d38894f18d08c7ed26b9448a2c0224a6d721cf8770cb8eb4b17372141058d",
        )

    def test_the_levels_state_both_sizes_and_a_run_may_differ(self):
        for name in cap.LEVELS:
            case = cap.load_level(name)
            self.assertEqual((case["document_kb"], case["turn_collections"]), (500, 3))
            self.assertEqual(
                case["stated"], {"document_kb": 500, "turn_collections": 3}
            )
        case = cap.load_level("level-small", document_kb=4, turn_collections=1)
        self.assertEqual((case["document_kb"], case["turn_collections"]), (4, 1))
        self.assertEqual(case["stated"], {"document_kb": 500, "turn_collections": 3})
        for shape in ({"document_kb": 3}, {"document_kb": 0}, {"turn_collections": 0}):
            with self.assertRaises(ValueError):
                cap.load_level("level-small", **shape)

    def test_the_receipt_states_the_bytes_and_names_another_size(self):
        # The fourth upload is the first of the windows: it is read whole and
        # then refused. Each tenant had 700 bytes stored before the run.
        run = Run(
            small(3, 1, document=1000, document_kb=8),
            stored_quota=700,
            refuse_upload=4,
        )
        # No rule failed; the refused document alone misses the share.
        self.assertIsNone(run.receipt.get("failure"))
        self.assertEqual(len(run.rows(kind="document", outcome="refused")), 1)
        kept = [r for rows in run.server.documents.values() for r in rows]
        self.assertGreater(len(kept), 3)
        self.assertEqual({len(r[4]) for r in kept}, {8000})
        self.assertTrue(all(r[5].endswith(".docx") for r in kept))
        # The build: its three documents, and the installation's own count
        # before the first of them and after the last.
        built = run.receipt["bytes"]["fixture"]
        self.assertEqual(
            built,
            {
                "documents_sent": 24000,
                "documents_sent_base64": 32004,
                "documents_accepted": 24000,
                "stored_before": [700],
                "stored_after": [24700],
            },
        )
        # The windows alone. The refused upload left whole and was not
        # accepted; the count of the installation rose by the accepted ones.
        later = len(kept) - 3
        volume = run.receipt["bytes"]["windows"]
        self.assertEqual(volume["documents_sent"], 8000 * (later + 1))
        self.assertEqual(volume["documents_sent_base64"], 10668 * (later + 1))
        self.assertEqual(volume["documents_accepted"], 8000 * later)
        self.assertEqual(volume["stored_before"], [24700])
        self.assertEqual(volume["stored_after"], [24700 + 8000 * later])
        opened = run.rows(kind="original", outcome="completed")
        self.assertTrue(opened)
        self.assertEqual(volume["originals_verified"], 8000 * len(opened))
        self.assertEqual(
            run.named(what="size", size="document_kb"),
            [
                {
                    "what": "size",
                    "reason": "the run differs from the level",
                    "size": "document_kb",
                    "stated": 4,
                    "run": 8,
                }
            ],
        )
        # Without that limit the installation states no count, and a run at
        # the level's sizes names no difference.
        plain = Run(small(3, 1))
        self.assertEqual(plain.receipt["bytes"]["fixture"]["stored_after"], [None])
        self.assertEqual(plain.receipt["bytes"]["windows"]["stored_after"], [None])
        self.assertFalse(plain.named(what="size", size="document_kb"))
        self.assertFalse(plain.named(what="size", size="turn_collections"))

    def test_each_tenant_has_its_own_count_and_a_used_fixture_no_build(self):
        case = small(3, 1, tenants=2, document=1000)
        with serving(stored_quota=50) as server, tempfile.TemporaryDirectory() as dir:
            file = Path(dir) / "fixture.json"
            first = Run(case, server=server, fixture=file)
            self.assertEqual(first.receipt["state"], "complete")
            volume = first.receipt["bytes"]
            self.assertEqual(volume["fixture"]["stored_before"], [50, 50])
            self.assertEqual(volume["fixture"]["stored_after"], [12050, 12050])
            self.assertEqual(volume["windows"]["stored_before"], [12050, 12050])
            # The busy tenant ingests more in the windows than the other.
            rose = [n - 12050 for n in volume["windows"]["stored_after"]]
            self.assertEqual(sum(rose), volume["windows"]["documents_accepted"])
            # Without the one document of the build in the sustained window.
            rose[first.receipt["vectors"]["renewed"]["tenant"]] -= 1000
            self.assertNotEqual(rose[0], rose[1])
            # A run on the built fixture loads nothing and says so.
            second = Run(case, server=server, fixture=file)
            self.assertEqual(second.receipt["state"], "complete")
            again = second.receipt["bytes"]
            self.assertIsNone(again["fixture"])
            self.assertEqual(
                again["windows"]["stored_before"], volume["windows"]["stored_after"]
            )

    def test_a_reading_that_fails_keeps_the_counts_and_closes_the_sessions(self):
        # The readings of the stored bytes in their order: after the build,
        # before the windows, after the windows. Each in turn is refused.
        reading = cap.stored
        for failing in (1, 2, 3):
            made = []

            def stored(client, tenant, made=made, failing=failing):
                made.append(tenant)
                if len(made) == failing:
                    server.faults["limits"] = True
                return reading(client, tenant)

            with (
                serving(stored_quota=700) as server,
                patch.object(cap, "stored", stored),
            ):
                run = Run(small(3, 1, document=1000), server=server)
                receipt = run.receipt
                self.assertEqual(
                    (run.exit, receipt["failure"], receipt["status"]), (1, "http", 503)
                )
                self.assertEqual(len(made), failing)
                # What was counted and read before is in the receipt; the
                # reading that failed is not, and no later part.
                volume = receipt["bytes"]
                built = volume["fixture"]
                self.assertEqual(
                    (built["documents_accepted"], built["stored_before"]),
                    (12000, [700]),
                )
                self.assertEqual("stored_after" in built, failing > 1)
                self.assertEqual("windows" in volume, failing > 1)
                windows = volume.get("windows", {})
                self.assertEqual("stored_before" in windows, failing > 2)
                self.assertNotIn("stored_after", windows)
                if failing > 1:
                    sent = windows["documents_sent"]
                    self.assertEqual(sent > 0, failing == 3)
                    self.assertEqual(bool(receipt["raw"]), failing == 3)
                # Every session that was started got its close.
                states = [row["state"] for row in server.sessions.values()]
                self.assertEqual(bool(states), failing > 1)
                self.assertEqual(set(states) - {"closed"}, set())

    def test_a_turn_searches_the_collections_of_its_runbook(self):
        run = Run(small(3, 1, turn_collections=1))
        self.assertEqual((run.exit, run.receipt["state"]), (0, "complete"))
        tenant = run.levels[0].tenants[0]
        self.assertEqual(tenant.groups, [["t0c0"], ["t0c1", "t0c2"]])
        # Sessions go to both runbooks in turn, and each turn cited only the
        # collection of its own.
        self.assertEqual(set(run.server.runbooks.values()), {"t0c0", "t0c1"})
        turns = run.rows(kind="turn_answer") + run.rows(kind="turn_retrieval")
        self.assertTrue(turns)
        self.assertFalse([r for r in run.receipt["raw"] if "rule" in r])
        self.assertEqual(
            [e["run"] for e in run.named(what="size", size="turn_collections")], [1]
        )
        # Two public collections are enough for turns over one, and too few
        # for the three of the level.
        self.assertFalse(run.named(what="fixture", reason=cap.TURN_LIMIT))
        self.assertTrue(Run(small(3, 1)).named(what="fixture", reason=cap.TURN_LIMIT))
        # A turn that answers from the collections of another runbook fails.
        other = Run(small(3, 1, turn_collections=1), other_runbook=1)
        self.assertEqual(
            [r["rule"] for r in other.receipt["raw"] if "rule" in r], ["user"]
        )

    def test_a_tenant_gets_a_runbook_for_each_group_of_collections(self):
        sent = []

        def call(actor, route, body=None, **more):
            sent.append((route, body))
            return {}

        cols = [f"c{n}" for n in range(5)]
        tenant = cap.Tenant(call, ("rw", "w", 0), ("mgmt", "m", 0), cols, [], 7)
        tenant.kb = 4
        tenant.split(2)
        self.assertEqual(tenant.groups, [["c0", "c1"], ["c2", "c3", "c4"]])
        tenant.configure("http://127.0.0.1:9")
        books = [body for route, body in sent if route == "/v1/runbooks"]
        self.assertEqual([b["metadata"]["name"] for b in books], ["c0", "c2"])
        listed = [
            [(c["name"], c["accessLevel"]) for c in b["spec"]["collections"]]
            for b in books
        ]
        self.assertEqual(
            listed, [[("c0", 0), ("c1", 0)], [("c2", 0), ("c3", 0), ("c4", 1)]]
        )
        kinds = {
            m
            for b in books
            for c in b["spec"]["collections"]
            for m in c["sources"]["mediaTypes"]
        }
        self.assertEqual(kinds, {cap.DOCX})
        self.assertEqual(tenant.path("c1", 12), "c1/12.docx")
        # More collections for a turn than the tenant has: one runbook, as
        # in the older cases.
        tenant.split(9)
        self.assertEqual(tenant.groups, [cols])
        # Collections that are left over belong to the last runbook, so no
        # turn searches fewer than the level says.
        cols = [f"c{n}" for n in range(9)]
        tenant = cap.Tenant(call, ("rw", "w", 0), ("mgmt", "m", 0), cols, [], 7)
        tenant.split(3)
        self.assertEqual(tenant.groups, [cols[:3], cols[3:]])


class Writers(unittest.TestCase):
    """The build with several writer processes side by side."""

    def test_several_writers_load_the_same_documents(self):
        def loaded(writers):
            case = dict(
                small(3, 1, tenants=2, generators=writers),
                documents=40,
                largest_collection=100,
                vector_documents=3,
            )
            with serving() as server:
                origin = cap.target(f"http://127.0.0.1:{server.server_port}", None)
                client = cap.Client(origin, [None, None])
                tenants = []
                for i in range(2):
                    cols = [f"t{i}c{j}" for j in range(3)]
                    rw, manager = (f"rw{i}", "writer", i), (f"mgmt{i}", "manager", i)
                    tenant = cap.Tenant(
                        client.call, rw, manager, cols, [], case["seed"]
                    )
                    tenant.kb = case["document_kb"]
                    tenants.append(tenant)
                data = {"loaded": 0}
                with contextlib.closing(client):
                    digest = cap.load_documents(case, client, tenants, data)
                    self.assertEqual(data.pop("fixture"), {"writers": writers})
                    # Several writers leave no record for later: each was
                    # looked up by the process that started them.
                    self.assertEqual(any(client.pending), writers == 1)
                    for tenant in tenants:
                        client.drain(tenant.manager)
                self.assertEqual(client.checked, 40)
                kept = {
                    col: sorted((row[0], row[2]) for row in rows)
                    for col, rows in server.documents.items()
                }
            held = [(t.sources, dict(t.counts), t.sent) for t in tenants]
            return digest, data, held, kept

        one, three = loaded(1), loaded(3)
        self.assertEqual(one, three)
        self.assertEqual(one[1], {"loaded": 40})
        # The largest collection first, then the mean of a collection for
        # each one with learned vectors, and the rest spread over the others.
        self.assertEqual(
            {col: len(rows) for col, rows in one[3].items()},
            {"t0c0": 10, "t0c1": 3, "t0c2": 8, "t1c0": 3, "t1c1": 8, "t1c2": 8},
        )
        self.assertEqual(sum(sent[2] for _, _, sent in one[2]), 40 * 4000)

    def test_the_facts_of_a_lineage_arrive_in_order_whatever_the_writers(self):
        shapes = []
        for writers in (1, 3):
            case = small(3, 1, tenants=2, generators=writers)
            run = Run(case)
            self.assertEqual((run.exit, run.receipt["state"]), (0, "complete"))
            self.assertEqual(run.receipt["fixture"]["writers"], writers)
            built = []
            for facts in run.server.facts.values():
                keys = [fact["key"] for fact in facts]
                fill = [key for key in keys if key.startswith("k")]
                # Complete and in order, and before every fact of the windows.
                self.assertEqual(fill, [f"k{n}" for n in range(len(fill))])
                self.assertEqual(keys[: len(fill)], fill)
                built.append(len(fill))
            self.assertEqual(sorted(built), sorted(cap.lineage_sizes(case)))
            self.assertEqual(run.receipt["facts_loaded"], case["facts"])
            # The reads of the windows were compared with what was written.
            self.assertTrue(run.rows(kind="fact_read", outcome="completed"))
            shapes.append(sorted(built))
        self.assertEqual(*shapes)

    def test_a_fact_out_of_order_or_not_kept_fails_the_build(self):
        # The long lineage has the keys k0 to k9, the others k0 and k1. A
        # fact in its middle that is acknowledged and not kept gives the next
        # one its sequence number again, which the writer of the lineage
        # sees. Its last fact has none after it: only the reading after the
        # build shows that it is missing.
        for writers in (1, 3):
            for key, failure in (("k4", "history"), ("k9", "facts")):
                with self.subTest(writers=writers, key=key):
                    case = small(3, 1, tenants=2, generators=writers)
                    run = Run(case, lost_fact=key)
                    self.assertEqual((run.exit, run.receipt["failure"]), (1, failure))
                    self.assertEqual(run.receipt["stage"], "facts")
        # Every append is acknowledged in order, and the facts that are read
        # afterwards are not the ones that the writers reported.
        run = Run(small(3, 1, tenants=2, generators=3), old_facts=True)
        self.assertEqual((run.exit, run.receipt["failure"]), (1, "facts"))

    def test_a_fact_that_no_writer_sent_or_a_lineage_given_twice_fails_the_build(self):
        for writers in (1, 3):
            for fault in ({"added_fact": "k9"}, {"same_version": 2}):
                with self.subTest(writers=writers, fault=fault):
                    run = Run(small(3, 1, tenants=2, generators=writers), **fault)
                    self.assertEqual((run.exit, run.receipt["failure"]), (1, "facts"))
                    self.assertEqual(run.receipt["stage"], "facts")

    def test_a_build_takes_only_the_facts_that_its_writer_reported(self):
        rows = [
            {
                "version_id": "v",
                "status": "accepted",
                "claim_type": "fact",
                "subject": "orchard",
                "value": "cedar",
                "seq": n + 1,
                "key": f"k{n}",
            }
            for n in range(4)
        ]
        tail = [[n + 1, f"k{n}"] for n in range(3)]
        proof = {"id": "v", "count": 3, "top": 3, "tail": tail, "open": []}
        t = types.SimpleNamespace(rw=None, call=lambda who, path: {"facts": rows})
        # A later run takes a fact above the newest known one as what a run
        # that ended early left. A build that has just ended does not.
        self.assertEqual(cap.Level.known(t, proof)["count"], 4)
        with self.assertRaises(cap.Broken):
            cap.Level.known(t, proof, exact=True)
        del rows[-1]
        self.assertEqual(cap.Level.known(t, proof, exact=True)["count"], 3)

    def test_a_writer_reports_what_was_acknowledged_before_a_failure(self):
        case = dict(small(3, 1, tenants=2), documents=40)

        def writing(stage, **faults):
            with serving(**faults) as server:
                origin = cap.target(f"http://127.0.0.1:{server.server_port}", None)
                client = cap.Client(origin, [None, None])
                tenants = []
                for i in range(2):
                    cols = [f"t{i}c{j}" for j in range(3)]
                    rw = (f"rw{i}", "writer", i)
                    tenant = cap.Tenant(client.call, rw, None, cols, [], case["seed"])
                    tenant.kb = case["document_kb"]
                    tenants.append(tenant)
                said = []
                with contextlib.closing(client), self.assertRaises(Exception) as e:
                    cap.STAGES[stage](case, client, tenants, 0, 1, said.append)
                # Nothing is left with the writer: all of it was reported.
                self.assertFalse(any((*client.pending, *client.maybe)))
            return said, e.exception

        # The third upload is refused: the two before it are reported with
        # their records and with the bytes that were sent, then the failure.
        said, failure = writing("documents", refuse_upload=3)
        self.assertEqual((type(failure), failure.status), (cap.Problem, 503))
        self.assertEqual([message[0] for message in said], ["documents"])
        self.assertEqual([row[0] for row in said[0][2]], [0, 1])
        # A refusal at the door has no record to look for. It is counted
        # by its name and goes with the report.
        records, early = said[0][1]
        self.assertEqual([r[3] for r in records], [200, 200])
        self.assertEqual(early, {"overloaded": 1})
        # Three uploads were sent whole, the refused one among them, and two
        # were accepted.
        self.assertEqual(sum(sent[0] for sent in said[0][3]), 3 * 4000)
        self.assertEqual(sum(sent[2] for sent in said[0][3]), 2 * 4000)
        # The sixth fact of the long lineage gets the number of the fifth.
        said, failure = writing("facts", lost_fact="k4")
        self.assertEqual((type(failure), str(failure)), (cap.Broken, "history"))
        self.assertEqual([(message[0], message[2]) for message in said], [("facts", 5)])
        self.assertEqual(len(said[0][1][0]), 7)

    def test_the_number_of_generators_is_bounded(self):
        self.assertEqual(cap.load_level("level-small")["generators"], 1)
        self.assertEqual(cap.load_level("level-small", generators=8)["generators"], 8)
        for count in (0, 65, 2.0, True):
            with self.assertRaises(ValueError):
                cap.load_level("level-small", generators=count)


class Played:
    """Stands in for the processes of the writers and for their pipes. Each
    writer says what its script holds. After that its pipe ends if its
    process has ended, and says nothing until the process is ended if not;
    EOFError in a script is a pipe that ended."""

    class Line:
        def __init__(self, said, ended):
            self.said, self.ended, self.closed = list(said), ended, False

        def recv(self):
            if not self.said:
                self.ended.wait()
                raise EOFError
            if self.said[0] is EOFError:
                raise EOFError
            return self.said.pop(0)

        def close(self):
            self.closed = True

    class Worker:
        def __init__(self, code, stuck=False):
            # None is a process that does not end by itself, and not when
            # it is asked to. A stuck one cannot be stopped at all.
            self.exitcode, self.calls, self.stuck = code, [], stuck
            self.ended = threading.Event()
            self.after = self.ended.set
            if code is not None:
                self.ended.set()

        def start(self):
            self.calls.append("start")

        def is_alive(self):
            return self.exitcode is None

        def terminate(self):
            self.calls.append("terminate")
            if self.stuck:
                raise OSError("denied")

        def kill(self):
            self.calls.append("kill")
            if self.stuck:
                raise OSError("denied")
            self.exitcode = -9
            self.after()

        def join(self, timeout=None):
            self.calls.append("join")

    def __init__(self, *writers, quiet=30, reading=0):
        """`quiet` stands for the seconds that a writer may be silent and
        `reading` for those that one reading of the audit report takes."""
        self.workers = [self.Worker(*how) for _, *how in writers]
        self.lines = [
            self.Line(said, worker.ended)
            for (said, *_), worker in zip(writers, self.workers)
        ]
        self.made = 0
        self.quiet, self.reading = quiet, reading
        self.drained = []

    def Pipe(self, duplex=False):
        return self.lines[self.made], types.SimpleNamespace(close=lambda: None)

    def Process(self, target, args, daemon):
        self.made += 1
        return self.workers[self.made - 1]

    @contextlib.contextmanager
    def on(self):
        """A client and two tenants for a stage that these writers play."""
        origin = cap.target("http://127.0.0.1:9", None)
        client = cap.Client(origin, [None, None])

        def drain(manager, wait=10, lost=None, deep=False):
            self.drained.append((manager[2], wait, deep))
            time.sleep(self.reading)
            client.pending[manager[2]].clear()

        client.drain = drain
        tenants = []
        for i in range(2):
            rw, manager = (f"rw{i}", "writer", i), (f"mgmt{i}", "manager", i)
            cols = [f"t{i}c{j}" for j in range(3)]
            tenants.append(cap.Tenant(client.call, rw, manager, cols, [], 1))
        with (
            patch.object(cap.multiprocessing, "get_context", lambda kind: self),
            patch.object(cap, "QUIET", self.quiet),
        ):
            yield client, tenants


NONE = [[], {}]


class WriterProcesses(unittest.TestCase):
    """What the process that starts the writers does when one of them fails,
    ends or says nothing. The processes are played."""

    def stage(self, *writers, played=None, **how):
        played, note, took = played or Played(*writers, **how), {}, []
        failure = None
        start = time.monotonic()
        with played.on() as (client, tenants):
            try:
                cap.side_by_side(
                    client,
                    tenants,
                    {},
                    "facts",
                    len(played.workers),
                    lambda *message: took.append(message),
                    note,
                )
            except (cap.Broken, cap.Problem) as e:
                failure = e
        self.took = time.monotonic() - start
        return played, note, took, failure

    def test_writers_that_end_well_are_read_once_for_all(self):
        played, note, took, failure = self.stage(
            ([["facts", NONE, 3], ["done", NONE]], 0), ([["done", NONE]], 0)
        )
        self.assertIsNone(failure)
        self.assertEqual((note, took), ({"writers": 2}, [("facts", 3)]))
        # One deep reading for each tenant, none by a writer.
        self.assertEqual(
            played.drained, [(0, played.quiet, True), (1, played.quiet, True)]
        )
        for worker, line in zip(played.workers, played.lines):
            self.assertEqual(worker.calls, ["start", "join", "join"])
            self.assertTrue(line.closed)

    def test_a_writer_that_says_nothing_ends_the_stage(self):
        played, note, _, failure = self.stage(
            ([["done", NONE]], 0), ([], None), quiet=0.3
        )
        self.assertEqual(str(failure), "writer")
        self.assertEqual(note, {"writers": 2, "unreported_writers": 1})
        # It was waited for as long as a writer may be silent, and not for
        # a multiple of that.
        self.assertTrue(0.3 <= self.took < 3, self.took)
        self.assertEqual(
            played.workers[1].calls[1:], ["terminate", "join", "kill", "join"]
        )
        self.assertNotIn("terminate", played.workers[0].calls)
        self.assertTrue(all(line.closed for line in played.lines))
        # The records of a stage that failed are not read again.
        self.assertEqual(played.drained, [])

    def test_a_report_that_never_gets_whole_ends_the_stage(self):
        # Its pipe can be read and gives no message: the one who reads it
        # waits, and the stage does not wait with him.
        played, note, took, failure = self.stage(
            ([["facts", NONE, 3]], None), ([["done", NONE]], 0), quiet=0.3
        )
        self.assertEqual(str(failure), "writer")
        self.assertEqual(took, [("facts", 3)])
        self.assertEqual(note, {"writers": 2, "unreported_writers": 1})
        self.assertTrue(0.3 <= self.took < 3, self.took)
        self.assertIn("kill", played.workers[0].calls)
        self.assertTrue(all(line.closed for line in played.lines))

    @unittest.skipIf(os.name == "nt", "a pipe here carries whole messages only")
    def test_a_message_that_stops_in_the_middle_ends_the_stage(self):
        # A pipe of the system: the length of a long message and its first
        # bytes arrive, and no more.
        ours, theirs = multiprocessing.Pipe(duplex=False)
        os.write(theirs.fileno(), struct.pack("!i", 1 << 20) + b"begun")
        played = Played(([], None), quiet=0.3)
        played.lines = [ours]
        played.workers[0].after = theirs.close
        _, note, _, failure = self.stage(played=played)
        self.assertEqual(str(failure), "writer")
        self.assertEqual(note, {"writers": 1, "unreported_writers": 1})
        self.assertTrue(0.3 <= self.took < 3, self.took)
        self.assertTrue(ours.closed)

    def test_the_time_of_a_reading_is_not_the_silence_of_a_writer(self):
        # The first writer reports so many records that they are looked up
        # at once, and that takes longer than a writer may be silent. The
        # writers could not be heard meanwhile.
        records = [[0, f"r{n}", "user", 200, None] for n in range(1000)]
        played, note, took, failure = self.stage(
            ([["facts", [records, {}], 3], ["done", NONE]], 0),
            ([["done", NONE]], 0),
            quiet=0.3,
            reading=0.5,
        )
        self.assertIsNone(failure)
        self.assertEqual((note, took), ({"writers": 2}, [("facts", 3)]))
        self.assertEqual([idx for idx, _, _ in played.drained], [0, 0, 1])

    def test_a_writer_whose_pipe_ends_before_it_is_done_ends_the_stage(self):
        played, note, took, failure = self.stage(
            ([["facts", NONE, 3], EOFError], 1), ([], None)
        )
        self.assertEqual(str(failure), "writer")
        self.assertEqual(took, [("facts", 3)])
        self.assertEqual(note, {"writers": 2, "unreported_writers": 2})
        self.assertIn("terminate", played.workers[1].calls)

    def test_a_writer_is_done_only_when_its_process_ended_without_an_error(self):
        for code in (1, -15, None):
            with self.subTest(code=code):
                played, _, _, failure = self.stage(([["done", NONE]], code))
                self.assertEqual(str(failure), "writer")
                self.assertEqual(played.drained, [])
                # A process that does not end is ended.
                self.assertEqual("kill" in played.workers[0].calls, code is None)

    def test_what_a_writer_sent_before_a_refusal_is_counted(self):
        case = dict(small(3, 1, tenants=2, generators=2), documents=40)
        places = [cap.placed(case, n, 6) for n in (0, 2)]
        first = [[0, "r1", "user", 200, None], [1, "r2", "user", 200, None]]
        last = [[0, "r3", "user", 503, "document"]]
        rows = [[0, places[0], "s0", "d0"], [2, places[1], "s2", "d2"]]
        played = Played(
            (
                [
                    ["documents", [first, {}], rows, [[2, 2, 8000], [1, 0, 0]]],
                    ["documents", [[], {"overloaded": 2}], [], [[3, 3, 0], [0, 0, 0]]],
                    ["failed", [last, {"overloaded": 1}], "http", 503],
                ],
                1,
            ),
            ([], None),
        )
        data = {"loaded": 0}
        with played.on() as (client, tenants):
            with self.assertRaises(cap.Problem) as e:
                cap.load_documents(case, client, tenants, data)
            self.assertEqual(e.exception.status, 503)
            # The documents, the bytes and the records that it reported, the
            # refusal among them with its name; the other writer was stopped
            # before its last report.
            self.assertEqual(data["loaded"], 2)
            self.assertEqual(data["fixture"], {"writers": 2, "unreported_writers": 1})
            self.assertEqual([t.sent for t in tenants], [[5, 5, 8000], [1, 0, 0]])
            self.assertEqual(sum(len(t.sources) for t in tenants), 2)
            self.assertEqual(
                client.pending, [{"r1": ("user", 200)}, {"r2": ("user", 200)}]
            )
            self.assertEqual(client.maybe, [{"r3": ("user", 503)}, {}])
            self.assertEqual(client.named, [{"r3": "document"}, {}])
            # The refusals that came before any record, each counted once.
            self.assertEqual(client.early, {"overloaded": 3})
        self.assertEqual(played.drained, [])

    def test_a_writer_that_cannot_be_stopped_leaves_the_failure_as_it_was(self):
        # The first writer is refused. The second can be neither ended nor
        # killed, and the third, after it, is still stopped.
        case = dict(small(3, 1, tenants=2, generators=3), documents=40)
        played = Played(
            ([["failed", NONE, "http", 503]], 1),
            ([], None, True),
            ([], None),
            quiet=0.3,
        )

        def drive(case, args, data):
            data["loaded"] = 0
            with played.on() as (client, tenants):
                cap.load_documents(case, client, tenants, data)

        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "receipt"
            code = cap.record(path, case, None, runner=drive)
            receipt = json.loads(path.read_bytes())
        try:
            self.assertEqual(
                (code, receipt["failure"], receipt["status"]), (1, "http", 503)
            )
            self.assertEqual(
                receipt["fixture"],
                {
                    "writers": 3,
                    "unreported_writers": 2,
                    "writers_left_running": 1,
                    "readers_left_running": 1,
                },
            )
            # Both were told to end, waited for, killed and waited for again.
            for worker in played.workers[1:]:
                self.assertEqual(
                    worker.calls[1:], ["terminate", "join", "kill", "join"]
                )
            self.assertTrue(played.workers[1].is_alive())
            self.assertFalse(played.workers[2].is_alive())
            self.assertTrue(all(line.closed for line in played.lines))
        finally:
            # The reader of the writer that stayed is let go.
            played.workers[1].ended.set()

    def test_a_build_that_fails_says_in_its_receipt_what_was_sent(self):
        case = dict(small(3, 1, tenants=2, generators=2), documents=600)
        readings = []

        def drive(case, args, data):
            origin = cap.target(f"http://127.0.0.1:{server.server_port}", None)
            pairs = [{"rw": f"rw{i}", "mgmt": f"mgmt{i}"} for i in range(2)]
            client = cap.Client(origin, pairs)
            data["pre_capture_refusals"] = client.early
            with contextlib.closing(client):
                fixture = types.SimpleNamespace(server_address=("127.0.0.1", 9))
                cap.setup(case, pairs, client, fixture, data)

        def index(self, known):
            raise cap.Broken("index")

        # All documents arrive and the index is not built.
        with (
            serving(stored_quota=700) as server,
            patch.object(cap.Tenant, "configure", lambda self, endpoint: None),
            patch.object(cap.Tenant, "build", index),
            patch.object(cap, "stored", lambda *who: readings.append(who)),
            tempfile.TemporaryDirectory() as folder,
        ):
            path = Path(folder) / "receipt"
            code = cap.record(path, dict(case, generators=1), None, runner=drive)
            receipt = json.loads(path.read_bytes())
        self.assertEqual((code, receipt["failure"]), (1, "index"))
        built = receipt["bytes"]["fixture"]
        self.assertEqual(
            (built["documents_sent"], built["documents_accepted"]),
            (600 * 4000, 600 * 4000),
        )
        self.assertEqual(built["stored_before"], [700, 700])
        self.assertNotIn("stored_after", built)
        self.assertEqual(readings, [])

        # Writers in processes of their own. Upload 450 is refused: by then
        # one of the two has reported its first hundred documents.
        with (
            serving(refuse_upload=450, stored_quota=700) as server,
            patch.object(cap.Tenant, "configure", lambda self, endpoint: None),
            patch.object(cap, "stored", lambda *who: readings.append(who)),
            tempfile.TemporaryDirectory() as folder,
        ):
            path = Path(folder) / "receipt"
            code = cap.record(path, case, None, runner=drive)
            receipt = json.loads(path.read_bytes())
            uploads = server.uploads
        # The failure is the one of the writer.
        self.assertEqual(
            (code, receipt["state"], receipt["failure"], receipt["status"]),
            (1, "failed", "http", 503),
        )
        note = receipt["fixture"]
        self.assertEqual(note["writers"], 2)
        self.assertIn(note["unreported_writers"], (0, 1))
        # What the writers reported is there with the first reading of the
        # stored bytes. No second reading was made and none is named.
        built = receipt["bytes"]["fixture"]
        self.assertEqual(built["stored_before"], [700, 700])
        self.assertNotIn("stored_after", built)
        self.assertEqual(readings, [])
        # Every report carries its documents with their bytes: the accepted
        # bytes are those of the documents that were counted.
        self.assertEqual(built["documents_accepted"], 4000 * receipt["loaded"])
        self.assertLessEqual(100, receipt["loaded"])
        # The writer that was refused reported before it ended: its refused
        # upload had left whole and is counted by its name.
        self.assertEqual(receipt["pre_capture_refusals"], {"overloaded": 1})
        self.assertEqual(built["documents_sent"], built["documents_accepted"] + 4000)
        self.assertLessEqual(receipt["loaded"] + 1, uploads)


class Cases(unittest.TestCase):
    def test_each_level_holds_its_whole_mix(self):
        for name, rate in zip(cap.LEVELS, (20, 200, 1000, 3000)):
            case = cap.load_level(name)
            self.assertEqual(sum(case["mix"].values()), rate * 1000)
            self.assertEqual(case["chunks"], case["documents"] * 10)
            self.assertEqual(case["divided_by"], 1)
        case = cap.load_level("level-small")
        self.assertEqual(
            [case[k] for k in cap.LEVEL_SIZES],
            [1, 100, 10, 100000, 1000000, 100, 100000, 10000, 250000],
        )
        counts, seconds = cap.planned(case, "sustained")
        self.assertEqual(seconds, 3600)
        self.assertEqual(
            counts,
            dict(
                zip(
                    cap.KINDS,
                    (1440, 1080, 4680, 2520, 14400, 36000, 2520, 3600, 360, 5400),
                )
            ),
        )
        counts, seconds = cap.planned(case, "peak")
        self.assertEqual(
            (counts["search"], counts["document"], seconds), (4800, 120, 600)
        )

    def test_the_collections_are_spread_like_the_load(self):
        shown = {}
        for name in cap.LEVELS:
            case = cap.load_level(name)
            plan = cap.arranged(case)
            learned = [len(plan.learned_of(i)) for i in range(case["tenants"])]
            shown[name] = (plan.cols[:3], learned[:3], 0 in plan.learned)
            self.assertEqual(sum(plan.cols), case["collections"])
            self.assertEqual(sum(learned), case["vector_collections"])
            # Every tenant has what a turn searches and its private one.
            self.assertGreaterEqual(min(plan.cols), case["turn_collections"] + 1)
            self.assertLessEqual(max(plan.cols[1:], default=0), plan.cols[0])
        self.assertEqual(
            shown,
            {
                "level-small": ([10], [2], False),
                "level-medium": ([60, 20, 20], [6, 2, 2], False),
                "level-large": ([500, 27, 27], [50, 3, 3], False),
                "level-xl": ([4000, 53, 53], [400, 6, 6], True),
            },
        )
        # The documents: the largest collection with the first tenant, 100,000
        # passages in each collection with learned vectors, the rest even.
        for name, wide, rest in (
            ("level-small", 25000, (7857, 7858)),
            ("level-medium", 200000, (7865, 7866)),
        ):
            case = cap.load_level(name)
            plan = cap.arranged(case)
            held = Counter(plan.place(n) for n in range(case["documents"]))
            self.assertEqual(held[0], wide)
            self.assertEqual({held[at] for at in plan.learned}, {10000})
            others = set(range(1, case["collections"])) - set(plan.learned)
            self.assertLessEqual({held[at] for at in others}, set(rest))
            # A variant run sends the load otherwise and has the same fixture.
            other = cap.load_level(name, variant="only-search")
            self.assertIs(cap.arranged(other), plan)
        self.assertIs(
            cap.arranged(cap.load_level("level-medium", variant="even-tenants")),
            cap.arranged(cap.load_level("level-medium")),
        )

    def test_a_divided_case_has_the_layout_that_fits(self):
        # Too few collections for a turn: two for every tenant, and the
        # receipt will name the turns. The first tenant has no room beside
        # its largest collection, so the next tenant has the one collection
        # with learned vectors, and its size is an even part, because the
        # size of the level does not fit.
        case = cap.load_level("level-medium", divide=100)
        plan = cap.arranged(case)
        self.assertEqual((plan.cols, plan.learned), ([2, 2, 2], [2]))
        self.assertEqual(case["vector_collections"], 1)
        held = Counter(plan.place(n) for n in range(case["documents"]))
        self.assertEqual([held[at] for at in range(6)], [2000] + [1600] * 5)
        # One tenant with two collections has none.
        case = cap.load_level("level-small", divide=10)
        self.assertEqual(cap.arranged(case).learned, [])
        self.assertEqual(case["vector_collections"], 0)
        # Ten collections: the first tenant has its share and one collection
        # with learned vectors, which is not the largest.
        case = cap.load_level("level-medium", divide=10)
        plan = cap.arranged(case)
        self.assertEqual((plan.cols, plan.learned), ([6, 2, 2], [1]))
        held = Counter(plan.place(n) for n in range(case["documents"]))
        self.assertEqual((held[0], held[1]), (20000, 10000))
        self.assertEqual(sum(held.values()), case["documents"])
        self.assertGreater(min(held[at] for at in range(10)), 0)
        # A divisor that does not divide the collections evenly: the size of
        # a collection with learned vectors is the one of the level, not the
        # mean of the divided case.
        case = cap.load_level("level-medium", divide=6)
        plan = cap.arranged(case)
        held = Counter(plan.place(n) for n in range(case["documents"]))
        self.assertEqual((case["documents"], case["collections"]), (166666, 16))
        self.assertEqual([held[at] for at in plan.learned], [10000])
        self.assertEqual(sum(held.values()), case["documents"])
        # Where that size does not fit beside the largest collection, every
        # other collection has an even part of what is left.
        tight = dict(case, documents=33353, chunks=333530)
        plan = cap.arranged(tight)
        held = Counter(plan.place(n) for n in range(tight["documents"]))
        self.assertEqual([held[at] for at in range(16)], [33333] + [2] * 5 + [1] * 10)
        # The largest collection stays the largest, with the passages of the
        # case, and no collection is empty. The size of the level would make
        # the second tenant's collection the largest at medium divided by 21
        # and the private one at small divided by 3.
        for name, divide, wide, learned, rest in (
            ("level-medium", 21, 9523, [7619], (7619, 7620)),
            ("level-small", 3, 11111, [11111], (11111,)),
            ("level-small", 2, 12500, [10000], (9166, 9167)),
            ("level-large", 500, 2000, [257], (256, 257)),
            ("level-xl", 62, 32258, [4000] * 7, (3643, 3644)),
        ):
            case = cap.load_level(name, divide=divide)
            plan = cap.arranged(case)
            held = Counter(plan.place(n) for n in range(case["documents"]))
            self.assertEqual(held[0] * 10, case["largest_collection"])
            self.assertEqual(held[0], wide)
            self.assertEqual([held[at] for at in plan.learned if at], learned)
            others = [held[at] for at in range(1, case["collections"])]
            self.assertLessEqual(max(others), held[0])
            self.assertLessEqual(set(others) - set(learned), set(rest))
            self.assertEqual(sum(held.values()), case["documents"])
        # What a tenant cannot hold of its part goes to the tenants with
        # room, and the number of the case is the number that is laid out,
        # in a variant run as well.
        for variant in (None, "even-tenants", "only-search"):
            case = cap.load_level("level-xl", divide=62, variant=variant)
            plan = cap.arranged(case)
            parts = [len(plan.learned_of(i)) for i in range(case["tenants"])]
            self.assertEqual((case["collections"], plan.cols[0]), (80, 4))
            self.assertEqual(parts[:5], [3, 2, 2, 1, 0])
            self.assertEqual(sum(parts), case["vector_collections"])
            self.assertEqual(case["vector_collections"], 8)
        # More than all public collections can hold: as many as fit, and the
        # same layout from that number.
        full = dict(cap.load_level("level-medium", divide=10), vector_collections=50)
        plan = cap.arranged(full)
        self.assertEqual(plan.learned, [1, 2, 3, 4, 6, 8])
        again = cap.arranged(dict(full, vector_collections=len(plan.learned)))
        self.assertEqual(again.learned, plan.learned)

    def test_level_cases_are_closed_and_leave_the_old_cases_alone(self):
        for path, key, value in [
            (("levels",), "extra", 1),
            (("levels", "level-small"), "extra", 1),
            (("levels", "level-xl", "mix"), "extra", 1),
            (("levels", "level-medium", "mix"), "search", 40001),
            (("levels", "level-large"), "chunks", 1),
            (("levels", "level-medium"), "largest_collection", 2000005),
            (("levels", "level-medium"), "largest_collection", 10),
            # More collections with learned vectors than a tenant can hold
            # beside its largest and its private one.
            (("levels", "level-medium"), "vector_collections", 99),
            (("levels", "level-small"), "vector_collections", 9),
            (("levels", "level-xl"), "vectors_in_largest", 1),
            (("levels", "level-small", "objectives"), "lost_audit", 1),
        ]:
            doc = json.loads(cap.FILE.read_bytes())
            row = doc
            for step in path:
                row = row[step]
            row[key] = value
            with self.subTest(path=path, key=key), self.assertRaises(ValueError):
                cap.load_level("level-small", json.dumps(doc))
            with self.subTest(path=path, old=True), self.assertRaises(ValueError):
                cap.load("smoke", json.dumps(doc))
        with self.assertRaises(ValueError):
            cap.load("level-small")
        with self.assertRaises(ValueError):
            cap.load_level("small")

    def test_a_file_without_level_cases_still_loads_its_old_cases(self):
        doc = json.loads(cap.FILE.read_bytes())
        del doc["levels"]
        self.assertEqual(cap.load("smoke", json.dumps(doc)), cap.load("smoke"))
        with self.assertRaises(ValueError):
            cap.load_level("level-small", json.dumps(doc))

    def test_a_divided_level_keeps_its_shape(self):
        case = cap.load_level("level-xl", divide=1000)
        t, u, c, d, h, n, f, big, wide = (case[k] for k in cap.LEVEL_SIZES)
        self.assertEqual((t, u, c, d, h), (20, 50, 40, 20000, 200000))
        self.assertEqual((n, f, big, wide), (100, 100000, 100, 20000))
        self.assertEqual(sum(case["mix"].values()), 3000)
        self.assertEqual(case["divided_by"], 1000)
        # One lineage holds every fact, and the largest collection is never
        # smaller than the mean: the case states what the fixture will hold.
        case = cap.load_level("level-small", divide=100)
        self.assertEqual(
            [case[k] for k in cap.LEVEL_SIZES[3:]], [1000, 10000, 1, 1000, 1000, 5000]
        )
        self.assertIn("1, 2, 4, 8 and 16 Servers", cap.variants("level-xl"))
        self.assertEqual(cap.variants("level-large"), cap.VARIANTS)
        for bad in (0, -1, 1.5):
            with self.assertRaises(ValueError):
                cap.load_level("level-xl", divide=bad)

    def test_a_variant_run_changes_one_thing_of_the_case(self):
        base = cap.load_level("level-medium")
        only = cap.load_level("level-medium", variant="only-search")
        self.assertEqual(only["mix"], dict.fromkeys(cap.KINDS, 0) | {"search": 40000})
        even = cap.load_level("level-medium", variant="even-tenants")
        alone = cap.load_level("level-medium", variant="one-tenant")
        self.assertEqual(
            (base["hot_tenant_percent"], even["hot_tenant_percent"]), (60, None)
        )
        self.assertEqual(alone["hot_tenant_percent"], 100)
        hot = cap.load_level("level-medium", variant="hot-lineage")
        wide = cap.load_level("level-medium", variant="16-lineages")
        self.assertEqual((hot["lineage_spread"], wide["lineage_spread"]), (1, 16))
        # Every run leaves the rest of the case as it is.
        for case, changed in (
            (only, "mix"),
            (even, "hot_tenant_percent"),
            (alone, "hot_tenant_percent"),
            (hot, "lineage_spread"),
            (cap.load_level("level-medium", variant="quota-off"), None),
            (cap.load_level("level-xl", variant="servers-16"), None),
        ):
            like = cap.load_level(case["name"])
            rest = {k: v for k, v in case.items() if k not in ("variant", changed)}
            self.assertEqual(rest, {k: v for k, v in like.items() if k != changed})
        for name, run, divide in (
            ("level-medium", "servers-16", 1),
            ("level-medium", "both", 1),
            ("level-small", "even-tenants", 1),
            ("level-small", "one-tenant", 1),
            ("level-medium", "16-lineages", 100),
            ("level-small", "only-document", 1000),
        ):
            with self.subTest(run=run, name=name), self.assertRaises(ValueError):
                cap.load_level(name, divide=divide, variant=run)

    def test_the_lineage_runs_send_to_the_first_or_to_the_first_sixteen(self):
        def spread(case):
            level = cap.Level(case, [None], None, None)
            level.lineages[0] = list(range(40))
            return {level.lineage(0, n) for n in range(200)}

        case = small(3, 1)
        self.assertEqual(spread(case), set(range(40)))
        self.assertEqual(spread(dict(case, lineage_spread=1)), {0})
        self.assertEqual(spread(dict(case, lineage_spread=16)), set(range(16)))

    def test_timetable_spaces_each_kind_at_its_own_rate(self):
        events = list(cap.timetable({"search": 4, "append": 1}, 2))
        self.assertEqual(
            [(due, kind, j) for due, _, kind, j in events],
            [
                (0.25, "search", 0),
                (0.75, "search", 1),
                (1.0, "append", 0),
                (1.25, "search", 2),
                (1.75, "search", 3),
            ],
        )

    def test_hot_tenant_gets_its_share_evenly(self):
        case = small(1, 1, tenants=3)
        level = cap.Level(case, [None] * 3, None, None)
        placed = [level.place(j) for j in range(100)]
        self.assertEqual([placed.count(i) for i in range(3)], [60, 20, 20])
        self.assertLess(max(placed[j : j + 10].count(0) for j in range(90)), 8)

    def test_an_even_run_gives_every_tenant_the_same_number(self):
        case = small(1, 1, tenants=3, variant="even-tenants")
        level = cap.Level(case, [None] * 3, None, None)
        placed = [level.place(j) for j in range(100)]
        self.assertEqual(placed[:4], [0, 1, 2, 0])
        self.assertEqual([placed.count(i) for i in range(3)], [34, 33, 33])

    def test_a_servers_run_needs_that_many_configured_servers(self):
        class Reached(Exception):
            pass

        def client(count):
            def call(actor, path, *args, **more):
                if path == "/v1/limits":
                    return {"limits": [{"name": "requests", "value": 1}]}
                if path == "/v1/reports/scale":
                    pool = {"max_connections": 4}
                    return {"db_pool": pool, "replica_count": count, "admission": []}
                raise Reached

            return types.SimpleNamespace(call=call)

        pairs = [{"rw": "a", "mgmt": "b"}, {"rw": "c", "mgmt": "d"}]
        fixture = types.SimpleNamespace(server_address=("127.0.0.1", 1))
        for run, count, passes in (
            (None, 1, True),
            (None, 2, False),
            ("servers-1", 1, True),
            ("servers-2", 2, True),
            ("servers-2", 1, False),
            ("servers-2", 4, False),
        ):
            case = small(1, 1, variant=run)
            self.assertEqual(cap.servers(case), 2 if run == "servers-2" else 1)
            # Past the check of the settings the setup goes on to its next call.
            error = Reached if passes else cap.Broken
            with self.subTest(run=run, count=count), self.assertRaises(error):
                cap.setup(case, pairs, client(count), fixture, {})

    def test_a_variant_run_that_would_send_nothing_is_refused(self):
        def load(run, **shape):
            return cap.load_level("level-small", variant=run, **shape)

        # A rate above zero that gives no whole request in either window.
        with self.assertRaises(ValueError):
            load("only-document", seconds=1, peak_seconds=1)
        with self.assertRaises(ValueError):
            load("quota-off", divide=10001)
        # Requests in one window are enough.
        case = load("only-document", seconds=10, peak_seconds=1)
        counts = [cap.planned(case, p)[0]["document"] for p in ("sustained", "peak")]
        self.assertEqual(counts, [1, 0])

    def test_late_requests_are_not_sent_and_are_counted(self):
        rows = []
        with patch.object(cap, "clock", side_effect=[0, 9, 9, 9, 9, 9, 9, 9]):
            cap.offer_mix(
                rows,
                "peak",
                {"search": 2, "append": 1},
                3,
                2,
                lambda j: 0,
                lambda row, latest: self.fail("late start"),
            )
        self.assertEqual([r["outcome"] for r in rows], ["not_started"] * 3)
        self.assertEqual([r["kind"] for r in rows], ["search", "append", "search"])

    def test_the_window_is_waited_out_and_an_unavailable_request_is_not_sent(self):
        @contextlib.contextmanager
        def request(row, latest):
            if row["kind"] == "append":
                raise cap.Unstarted("no session is open")
            yield lambda: time.sleep(0.2)

        rows = []
        began = cap.clock()
        window, drain = cap.offer_mix(
            rows, "peak", {"search": 2, "append": 1}, 0.4, 4, lambda j: 0, request
        )
        self.assertGreaterEqual(cap.clock() - began, 0.4)
        self.assertGreaterEqual(window, 0.4)
        self.assertGreater(drain, 0.05)
        self.assertEqual(
            [(r["kind"], r["outcome"]) for r in rows],
            [
                ("search", "completed"),
                ("append", "not_started"),
                ("search", "completed"),
            ],
        )
        self.assertEqual(
            [r.get("unavailable") for r in rows], [None, "no session is open", None]
        )

    def test_audit_follows_the_cursor_and_awaits_a_result(self):
        pages = {
            "": {
                "entries": [
                    {"uid": "system", "status": 200},
                    {"request_id": "a", "uid": "u", "status": 200},
                ],
                "next_cursor": "c1",
                "next_before": "7",
            },
            "cursor=c1": {"entries": [{"request_id": "b", "uid": "u"}]},
        }
        asked = []

        def call(manager, path):
            asked.append(path.partition("limit=200")[2].lstrip("&"))
            return pages[asked[-1]]

        expected = {"a": ("u", 200), "b": ("u", 200)}
        lost = {}
        # An admission without a result is neither a record nor an error.
        self.assertEqual(cap.audit(call, None, expected, 0, lost=lost), 2)
        self.assertEqual(lost, {"b": ("u", 200)})
        self.assertEqual(asked, ["", "cursor=c1"])
        pages["cursor=c1"]["entries"][0]["status"] = 200
        lost = {}
        cap.audit(call, None, expected, 0, lost=lost)
        self.assertEqual(lost, {})
        pages["cursor=c1"]["entries"][0]["status"] = 500
        with self.assertRaises(cap.Broken):
            cap.audit(call, None, expected, 0, lost={})
        # A Server that offers no cursor is still read by time.
        del asked[:]
        pages[""].pop("next_cursor")
        pages["before=7"] = {
            "entries": [{"request_id": "b", "uid": "u", "status": 200}]
        }
        cap.audit(call, None, expected, 0)
        self.assertEqual(asked, ["", "before=7"])

    def test_a_result_behind_pages_of_recorded_refusals_is_found(self):
        # 4,000 refusals with their records are newer than the one result.
        refusals = {f"x{n}": ("u", 503) for n in range(4000)}
        rows = [{"request_id": k, "uid": "u", "status": 503} for k in refusals]
        rows.append({"request_id": "a", "uid": "u", "status": 200})

        def call(manager, path):
            at = int(path.partition("cursor=")[2] or 0)
            page = {"entries": rows[at : at + 200]}
            if at + 200 < len(rows):
                page["next_cursor"] = str(at + 200)
            return page

        maybe = dict(refusals)
        self.assertEqual(cap.audit(call, None, {"a": ("u", 200)}, 0, maybe=maybe), 1)
        self.assertEqual(maybe, {})
        # Without its record the result is missing, however many pages there are.
        del rows[-1]
        lost = {}
        cap.audit(call, None, {"a": ("u", 200)}, 0, lost=lost, maybe=dict(refusals))
        self.assertEqual(lost, {"a": ("u", 200)})

    def test_a_record_under_the_pages_of_other_writers_is_found(self):
        # 30 full pages of other requests are newer than the awaited record.
        rows = [{"request_id": f"x{n}", "uid": "u", "status": 200} for n in range(6000)]
        rows.append({"request_id": "a", "uid": "u", "status": 200})
        asked = []

        def call(manager, path):
            at = int(path.partition("cursor=")[2] or 0)
            asked.append(at)
            page = {"entries": rows[at : at + 200]}
            if at + 200 < len(rows):
                page["next_cursor"] = str(at + 200)
            return page

        expected = {"a": ("u", 200)}
        # Each pass of the usual reading ends after 20 pages.
        with self.assertRaises(cap.Broken):
            cap.audit(call, None, expected, 0.3)
        self.assertEqual(max(asked), 19 * 200)
        # The deep reading takes twice as many pages in its second pass.
        del asked[:]
        self.assertEqual(cap.audit(call, None, expected, 30, deep=True), 1)
        self.assertEqual((asked.count(0), max(asked)), (2, 6000))
        # A record that is nowhere is missing at the deadline, and the
        # reading ends there.
        del rows[-1]
        with self.assertRaises(cap.Broken):
            cap.audit(call, None, expected, 0.3, deep=True)

    def test_an_admission_seen_for_a_refusal_is_awaited(self):
        admission = {"request_id": "x", "uid": "u"}
        rows = [{"request_id": "a", "uid": "u", "status": 200}, admission]
        call = lambda manager, path: {"entries": rows}
        expected = {"a": ("u", 200)}
        # Unseen, the refusal needs no record.
        lost, maybe = {}, {"y": ("u", 503)}
        cap.audit(call, None, expected, 0, lost=lost, maybe=maybe)
        self.assertEqual((lost, maybe), ({}, {"y": ("u", 503)}))
        # Its admission was seen and no outcome came: it is missing.
        lost, maybe = {}, {"x": ("u", 503)}
        cap.audit(call, None, expected, 0, lost=lost, maybe=maybe)
        self.assertEqual((lost, maybe), ({"x": ("u", 503)}, {}))
        # The outcome that the caller was told confirms it, another fails.
        admission["status"] = 503
        lost, maybe = {}, {"x": ("u", 503)}
        cap.audit(call, None, expected, 0, lost=lost, maybe=maybe)
        self.assertEqual((lost, maybe), ({}, {}))
        admission["status"] = 200
        with self.assertRaises(cap.Broken):
            cap.audit(call, None, expected, 0, lost={}, maybe={"x": ("u", 503)})
        # An admission under another user is a wrong record at once.
        del admission["status"]
        with self.assertRaises(cap.Broken):
            cap.audit(call, None, expected, 0, lost={}, maybe={"x": ("v", 503)})
        # With nothing else to look for, the newest page is still read.
        lost, maybe = {}, {"x": ("u", 503)}
        cap.audit(call, None, {}, 0, lost=lost, maybe=maybe)
        self.assertEqual((lost, maybe), ({"x": ("u", 503)}, {}))

    def test_a_session_in_use_is_not_closed_and_a_closing_one_gets_no_turn(self):
        shelf = types.SimpleNamespace(groups=[["c0"]])
        level = cap.Level(small(1, 1), [shelf], None, None)
        soon = lambda: cap.clock() + 0.05
        with self.assertRaises(cap.Unstarted):
            level.take("turn_answer", 0, 0, soon())
        slot = level.slot(0, 0)
        slot.update(id="a", actor=("token", "user", 0))
        slot["ready"].set()
        level.recent[0].append(slot)
        held = level.take("turn_answer", 0, 0, soon())
        self.assertEqual((held, slot["users"]), ((slot, True), 1))
        close = 3 * level.lag + 2
        with self.assertRaisesRegex(cap.Unstarted, "in use"):
            level.take("session", 0, close, soon())
        # The close did not start, and the session is already out of the choice.
        with self.assertRaisesRegex(cap.Unstarted, "no session"):
            level.take("turn_retrieval", 0, 1, soon())
        with self.assertRaisesRegex(cap.Unstarted, "not open"):
            level.take("session", 0, 3 * level.behind + 1, soon())
        level.release(held)
        self.assertEqual(level.take("session", 0, close, soon()), (slot, False))
        # A session that never opened gives its read up at the latest start.
        began = cap.clock()
        with self.assertRaisesRegex(cap.Unstarted, "not open"):
            level.take("session", 0, 3 * (level.behind + 9) + 1, soon())
        self.assertLess(cap.clock() - began, 1)


class Vectors(unittest.TestCase):
    """Learned vectors: from the runner's stand-in, built with the fixture,
    built once more in the sustained window, and counted apart."""

    def test_the_stand_in_gives_each_text_its_vector_and_no_model_is_behind_it(self):
        def ask(origin, path, body=None):
            with contextlib.closing(cap.connect(origin, 10)) as conn:
                conn.request("POST" if body else "GET", path, body and json.dumps(body))
                return json.loads(conn.getresponse().read())

        with cap.stand_in() as fixture:
            origin = cap.target(cap.endpoint(fixture), None)
            models = ask(origin, "/v1/models")["data"]
            self.assertEqual(
                {(m["id"], m["stage"], m.get("dimensions")) for m in models},
                {(cap.EMBED, "embedding", 768), (cap.RERANK, "reranking", None)},
            )
            texts = ["cedar", "harvest", "cedar"]
            rows = ask(origin, "/v1/embeddings", {"model": cap.EMBED, "input": texts})
            first, second, again = (row["embedding"] for row in rows["data"])
            self.assertEqual([row["index"] for row in rows["data"]], [0, 1, 2])
            self.assertEqual((len(first), first), (768, again))
            self.assertNotEqual(first, second)
            self.assertTrue(all(-1 <= value < 1 for value in first))
            body = {"model": cap.RERANK, "query": "cedar", "documents": texts}
            scores = ask(origin, "/v1/rerank", body)["results"]
            self.assertEqual(sorted(s["index"] for s in scores), [0, 1, 2])
            by = {s["index"]: s["relevance_score"] for s in scores}
            self.assertEqual(by[0], by[2])
            self.assertEqual(scores, ask(origin, "/v1/rerank", body)["results"])
            # Counted apart from the answers of the turns.
            self.assertEqual((fixture.embedded, fixture.reranked), ([3], [3, 3]))
            self.assertEqual(len(fixture.times), 0)
        # The same vector from another stand-in, at another port.
        with cap.stand_in() as other:
            origin = cap.target(cap.endpoint(other), None)
            rows = ask(origin, "/v1/embeddings", {"model": cap.EMBED, "input": texts})
            self.assertEqual(rows["data"][0]["embedding"], first)

    def test_a_run_builds_the_vectors_and_once_more_in_the_sustained_window(self):
        run = Run(small(4, 2))
        receipt, server = run.receipt, run.server
        self.assertEqual((run.exit, receipt["state"]), (0, "complete"))
        # The fixture: one collection of the tenant, every passage with a
        # vector from the stand-in at the address of the run.
        self.assertEqual(
            {k: v for k, v in receipt["fixture"]["vectors"].items() if k != "build_ms"},
            {
                "source": cap.STAND_IN,
                "kind": "random directions",
                "endpoint": run.endpoint,
                "dimensions": 768,
                "collections": 1,
                "passages": 10,
                "spaces": {"t0c1": "sem-" + cap.sha(run.endpoint.encode())[:8]},
            },
        )
        self.assertEqual(list(server.sources.values()), [run.endpoint])
        # The build in the window gave the collection one more document, made
        # a second index with every passage and put it into use.
        held = server.bindings["t0c1"]
        self.assertEqual(
            (held["state"], held["active_index_id"], held["known"]),
            ("enrolled", "learned-2", ["learned-1", "learned-2"]),
        )
        learned = receipt["vectors"]
        renewed = learned["renewed"]
        self.assertEqual(
            (
                renewed["collection"],
                renewed["passages_before"],
                renewed["passages"],
                renewed["within_the_window"],
            ),
            (1, 10, 20, True),
        )
        self.assertGreaterEqual(renewed["started_s"], 1)
        self.assertEqual(len(server.documents["t0c1"]), 2)
        self.assertEqual(learned["stand_in"]["vectors"], 30)
        # Every second search goes to that collection, and every turn.
        for phase in ("sustained", "peak"):
            searches = run.rows(kind="search", phase=phase)
            mine = [r for r in searches if r.get("learned")]
            self.assertEqual(len(mine) * 2, len(searches))
            self.assertEqual(
                learned["windows"][phase]["search"]["completed"], len(mine)
            )
            self.assertTrue(all(r["learned"] for r in run.rows(kind="turn_answer")))
        reasons = [entry.get("reason") for entry in receipt["level"]["not_reached"]]
        self.assertNotIn(cap.NO_VECTORS, reasons)
        self.assertNotIn(cap.NO_RENEWAL, reasons)
        self.assertEqual(receipt["level"]["notes"], [*cap.NOTES, cap.VECTOR_NOTE])
        self.assertEqual(learned["searches_without_scores"], 0)

    def test_a_case_without_such_collections_says_that_it_shows_nothing_of_them(self):
        run = Run(dict(small(3, 1), vector_collections=0))
        receipt = run.receipt
        self.assertEqual((run.exit, receipt["state"]), (0, "complete"))
        self.assertTrue(run.named(what="fixture", reason=cap.NO_VECTORS))
        self.assertNotIn("vectors", receipt)
        self.assertNotIn("vectors", receipt["fixture"])
        self.assertEqual(receipt["level"]["notes"], list(cap.NOTES))
        self.assertFalse(run.server.bindings)

    def test_vectors_that_are_not_whole_or_not_fit_fail_the_build(self):
        for fault in ({"unfit_probe": True}, {"missing_vector": 1}):
            run = Run(small(3, 1), **fault)
            self.assertEqual(
                (run.receipt["state"], run.receipt["failure"]), ("failed", "vectors")
            )
            # Nothing was put into use.
            states = [held["state"] for held in run.server.bindings.values()]
            self.assertEqual(states, [] if "unfit_probe" in fault else ["bound"])
        # The build in the window: the earlier vectors stay in use.
        run = Run(small(4, 2), missing_vector=2)
        self.assertEqual(
            (run.receipt["state"], run.receipt["failure"]), ("failed", "vectors")
        )
        self.assertEqual(run.server.bindings["t0c1"]["active_index_id"], "learned-1")

    def test_an_answer_without_the_learned_vectors_is_a_failed_assertion(self):
        # A search that another index answered, outside the moment of the
        # change in the window; the first such search is made before the
        # windows.
        run = Run(small(4, 2), earlier_index=2)
        self.assertEqual(run.receipt["state"], "failed")
        self.assertEqual(
            [r["kind"] for r in run.receipt["raw"] if r.get("rule") == "vectors"],
            ["search"],
        )
        self.assertEqual(run.receipt["objectives"]["failed_assertions"], "missed")
        # A turn that leaves out the scores of such a collection.
        run = Run(small(4, 2), unscored=1)
        rules = [r["kind"] for r in run.receipt["raw"] if r.get("rule") == "vectors"]
        self.assertEqual((run.receipt["state"], len(rules)), ("failed", 1))
        self.assertTrue(rules[0].startswith("turn"))
        # Too few passages of it among the first of a turn is no fault, and
        # it is counted.
        run = Run(small(4, 2), few_passages=1)
        self.assertEqual((run.exit, run.receipt["state"]), (0, "complete"))
        self.assertEqual(run.receipt["vectors"]["turns_without_scores"], 1)

    def test_a_fixture_keeps_its_vectors_only_at_the_address_of_its_build(self):
        case = small(3, 1, document=1000)
        with serving() as server, tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / "fixture.json"
            first = Run(case, server=server, fixture=file)
            self.assertEqual((first.exit, first.receipt["state"]), (0, "complete"))
            saved = json.loads(file.read_bytes())
            self.assertEqual(saved["vectors"], first.receipt["fixture"]["vectors"])
            port = int(first.endpoint.rsplit(":", 1)[1])
            sent = len(server.log)
            # Another port: refused by name before anything is sent.
            with socket.socket() as taken:
                taken.bind(("127.0.0.1", 0))
                other = taken.getsockname()[1]
            moved = Run(case, server=server, fixture=file, port=other)
            self.assertEqual(
                (moved.receipt["state"], moved.receipt["failure"]),
                ("failed", cap.MOVED),
            )
            self.assertEqual(len(server.log), sent)
            self.assertEqual(json.loads(file.read_bytes()), saved)
            # The runner itself starts nothing for such a file.
            with patch.object(cap, "execute") as execute:
                args = argparse.Namespace(fixture=file, stand_in_port=other)
                with self.assertRaises(cap.Broken) as raised:
                    cap.level_execute(case, args, {})
                self.assertEqual(str(raised.exception), cap.MOVED)
                execute.assert_not_called()
                args.stand_in_port = port
                cap.level_execute(case, args, {})
                execute.assert_called_once()
            # The port of the build: the vectors are found in use and no
            # vector of the fixture is asked for again.
            again = Run(case, server=server, fixture=file, port=port)
            receipt = again.receipt
            self.assertEqual((again.exit, receipt["state"]), (0, "complete"))
            self.assertEqual(receipt["fixture"]["vectors"], saved["vectors"])
            self.assertEqual(again.endpoint, first.endpoint)
            self.assertEqual(len(server.jobs), 3)
            # A file that says nothing of the vectors of such a case is no
            # fixture of this tool.
            for change in (
                {"vectors": None},
                {"vectors": dict(saved["vectors"], collections=2)},
                {"vectors": dict(saved["vectors"], dimensions=384)},
                {"vectors": dict(saved["vectors"], spaces={})},
            ):
                bad = dict(json.loads(file.read_bytes()), **change)
                bad["sha256"] = cap.Built.seal(bad)
                wrong = Path(folder) / "wrong.json"
                wrong.write_bytes(cap.canonical(bad))
                with self.assertRaises(cap.Broken) as raised:
                    cap.Built(wrong, case)
                self.assertEqual(str(raised.exception), "fixture")

    def test_a_later_run_takes_what_an_earlier_one_added_and_no_other_source(self):
        case = small(4, 2)
        with serving() as server, tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / "fixture.json"
            first = Run(case, server=server, fixture=file)
            self.assertEqual((first.exit, first.receipt["state"]), (0, "complete"))
            [tenant] = json.loads(file.read_bytes())["tenants"]
            [(path, _, _)] = tenant["added"]
            # The index now gives the document that the window added.
            self.assertEqual(path, "t0c1/" + server.documents["t0c1"][-1][5])
            server.faults["latest"] = True
            again = Run(case, server=server, fixture=file)
            self.assertEqual((again.exit, again.receipt["state"]), (0, "complete"))
            [tenant] = json.loads(file.read_bytes())["tenants"]
            self.assertEqual(len(tenant["added"]), 2)
            # The same name of a source with another space behind it.
            [name] = server.sources
            server.sources[name] += "/other"
            other = Run(case, server=server, fixture=file)
            self.assertEqual(
                (other.receipt["state"], other.receipt["failure"]),
                ("failed", "fixture"),
            )
            # Scores that are only preferred can be left out of a search.
            server.sources[name] = server.sources[name].removesuffix("/other")
            server.bindings["t0c1"]["policy"] = "prefer"
            other = Run(case, server=server, fixture=file)
            self.assertEqual(
                (other.receipt["state"], other.receipt["failure"]),
                ("failed", "fixture"),
            )

    def test_answers_while_vectors_change_come_from_the_old_or_the_new_index(self):
        tenant = cap.Tenant(
            None, ("rw", "writer", 0), ("mgmt", "manager", 0), ["a", "b"], [], 1
        )
        tenant.learned = ["a", "b"]
        tenant.indexes = {"a": "old", "b": "kept"}
        tenant.spaces = {"a": "s", "b": "s"}
        tenant.priors = {"a": "one", "b": "one"}
        now = [0.0]

        def search(index, sent, source="endpoint/s/768"):
            env = {"index_version": index, "provider_fingerprint": source}
            return tenant.staged(["a"], env=env, sent=sent)

        def refused(call, *args, **kwargs):
            with self.assertRaises(cap.Broken) as raised:
                call(*args, **kwargs)
            self.assertEqual(str(raised.exception), "vectors")

        hashed = "local/local-hash@1/256"
        with patch.object(cap, "clock", lambda: now[0]):
            now[0] = 10
            refused(search, "new", 9)
            refused(search, "one", 9, hashed)
            tenant.switching("a", "new")
            # Requests that ran across the change, in any order of answers.
            self.assertTrue(search("old", 9))
            self.assertFalse(search("one", 9, hashed))
            self.assertTrue(search("new", 9))
            self.assertTrue(search("old", 10))
            # Across the change too, only the index without learned vectors
            # answers without them.
            refused(search, "new", 9, hashed)
            refused(search, "old", 9, hashed)
            refused(search, "new", 9, "endpoint/other/768")
            stage = {"collection": "a", "stage": "embedding"}
            part = [dict(stage, applied=True, state="ready")]
            envs = {"a": {"index_version": "new"}}
            refused(tenant.staged, ["a"], part, envs=envs, sent=9)
            now[0] = 12
            tenant.switched("a")
            now[0] = 13
            self.assertTrue(search("old", 11))
            self.assertFalse(search("one", 11, hashed))
            # A request sent after the change has the new index only.
            self.assertTrue(search("new", 12.5))
            refused(search, "old", 12.5)
            refused(search, "one", 12.5, hashed)
            refused(search, "new", 12.5, "endpoint/other/768")
            # A turn over a second collection, whose vectors did not change.
            ready = {"applied": True, "state": "ready"}
            stages = [
                dict(ready, collection="a", stage=stage)
                for stage in ("embedding", "reranking")
            ]
            envs = {"a": {"index_version": "new"}, "b": {"index_version": "kept"}}
            refused(tenant.staged, ["a", "b"], stages, envs=envs, sent=12.5)
            both = stages + [dict(s, collection="b") for s in stages]
            self.assertTrue(tenant.staged(["a", "b"], both, envs=envs, sent=12.5))
            envs["b"] = {"index_version": "new"}
            refused(tenant.staged, ["a", "b"], both, envs=envs, sent=12.5)

    def test_an_upload_without_a_reply_is_taken_when_an_index_returns_it(self):
        def lost(*args, **kwargs):
            raise OSError("no reply")

        tenant = cap.Tenant(
            lost, ("rw", "writer", 0), ("mgmt", "manager", 0), ["a", "b"], [], 1
        )
        tenant.learned = ["a"]
        for col, n in (("a", 1000), ("a", 1001), ("b", 1002)):
            with self.assertRaises(OSError):
                tenant.ingest(col, n)

        def answer(col, n, content, also=()):
            hit = {
                "source_path": f"{col}/{n}.txt",
                "source_id": f"source-{n}",
                "source_content_hash": content,
                "chunk_id": f"chunk-{n}",
                "text": cap.passages(1, n)[0],
            }
            env = {"index_version": "new", "event_watermark": 0}
            for key in ("chunk_id", "source_id", "source_path"):
                env[key + "s"] = [hit[key]]
            env["source_content_hashes"] = [content]
            # A turn checks one hit at a time against the envelope of all.
            env["source_paths"] += [f"{col}/{m}.txt" for m in also]
            tenant.verify([hit], env, col)

        digest = cap.sha(cap.document(1, 1000, None))
        answer("a", 1000, digest, also=(1001,))
        # Another digest than the one sent, and a collection without learned
        # vectors, whose uploads are not kept.
        for col, n, rule in (("a", 1001, "provenance"), ("b", 1002, "tenant")):
            with self.assertRaises(cap.Broken) as raised:
                answer(col, n, digest)
            self.assertEqual(str(raised.exception), rule)
        # A later run is told of both, with the source where one is known.
        with tempfile.TemporaryDirectory() as folder:
            store = cap.Built(Path(folder) / "fixture.json", small(3, 1))
            self.assertEqual(
                [row[:2] for row in store.added(tenant)],
                [["a/1000.txt", "source-1000"], ["a/1001.txt", None]],
            )

    def test_a_search_with_one_hit_is_not_counted_as_scored(self):
        run = Run(small(4, 2), one_hit=True)
        self.assertEqual((run.exit, run.receipt["state"]), (0, "complete"))
        self.assertGreater(run.receipt["vectors"]["searches_without_scores"], 0)


class FactReads(unittest.TestCase):
    """A fact read is compared with what this run wrote to its lineage."""

    def setUp(self):
        self.shelf = shelf = Shelf()
        self.level = level = cap.Level(small(3, 1), [shelf], None, None)
        level.tail = 60
        level.lineages[0] = ["a", "b"]
        level.books[0] = [level.book(), level.book()]
        # The same keys in both lineages, as every lineage of a fixture has them.
        for at, (lineage, size) in enumerate((("a", 130), ("b", 70))):
            for key in range(size):
                level.fact(shelf, lineage, f"k{key}", level.books[0][at])
        level.phase = "sustained"

    def read(self, n=0):
        return self.level.fact_read(self.shelf, 0, n, None)

    def refused(self, n=0):
        with self.assertRaises(cap.Broken) as caught:
            self.read(n)
        self.assertEqual(str(caught.exception), "facts")

    def test_the_newest_facts_of_each_lineage_pass_before_and_after_appends(self):
        level, shelf = self.level, self.shelf
        # Of 130 facts written 69 are remembered, and they still cover a read.
        self.assertEqual(len(level.books[0][0]["order"]), 69)
        self.read(0)
        self.read(1)
        level.append(shelf, 0, 2, None)
        level.append(shelf, 0, 3, None)
        self.assertEqual(shelf.rows["a"][-1]["key"], "sustained2")
        self.assertEqual(shelf.rows["b"][-1]["key"], "sustained3")
        self.read(0)
        self.read(1)

    def test_an_append_under_way_may_be_in_the_answer_or_not(self):
        level, shelf = self.level, self.shelf
        level.books[0][0]["begun"].add("sustained8")
        self.read(0)
        shelf.write("a", "sustained8")
        self.read(0)
        # One write under way is one fact: it cannot fill two places.
        rows = shelf.rows["a"]
        twice = [*rows[-49:], dict(rows[-1], seq=rows[-1]["seq"] + 1)]
        shelf.answer = lambda lineage: twice
        self.refused(0)

    def test_appends_acknowledged_during_a_read_leave_no_gap_in_it(self):
        level, shelf = self.level, self.shelf
        rows = shelf.rows["a"]

        def during(cut):
            """Two appends are acknowledged while the read is under way."""

            def answer(lineage):
                shelf.answer = lambda lineage: rows[-50:]
                old = len(rows)
                level.append(shelf, 0, 2 * old, None)
                level.append(shelf, 0, 2 * old + 2, None)
                return cut(rows, old)

            return answer

        # The read ended before both, after the first, or after both.
        for cut in (
            lambda rows, old: rows[old - 50 : old],
            lambda rows, old: rows[old - 49 : old + 1],
            lambda rows, old: rows[old - 48 : old + 2],
        ):
            shelf.answer = during(cut)
            self.read(0)
        # It shows the second and leaves out the first.
        shelf.answer = during(lambda rows, old: [*rows[old - 49 : old], rows[old + 1]])
        self.refused(0)

    def test_the_facts_of_another_lineage_fail(self):
        shelf = self.shelf
        shelf.answer = lambda lineage: shelf.rows["b"][-50:]
        self.refused(0)
        # The same rows under the name of the lineage asked for: sequence
        # numbers 21 to 70 of the other lineage are not its newest facts.
        shelf.answer = lambda lineage: [
            dict(row, version_id="a") for row in shelf.rows["b"][-50:]
        ]
        self.refused(0)

    def test_an_answer_older_than_an_acknowledged_append_fails(self):
        level, shelf = self.level, self.shelf
        level.append(shelf, 0, 2, None)
        shelf.answer = lambda lineage: shelf.rows[lineage][:-1][-50:]
        self.refused(0)
        # The other lineage got no append: its newest facts are still right.
        shelf.answer = lambda lineage: shelf.rows[lineage][-50:]
        self.read(1)

    def test_a_key_this_run_did_not_write_fails(self):
        shelf = self.shelf
        shelf.write("a", "peak10")
        self.refused(0)

    def test_a_gap_a_wrong_order_or_a_fact_not_accepted_fails(self):
        shelf = self.shelf
        rows = shelf.rows["a"]
        for answer in (
            [*rows[-51:-30], *rows[-29:]],
            [*rows[-49:], rows[-50]],
            [*rows[-50:-1], dict(rows[-1], status="disputed")],
            rows[-49:],
        ):
            shelf.answer = lambda lineage, answer=answer: answer
            self.refused(0)


class Citations(unittest.TestCase):
    """A citation is kept for the originals only when its whole answer passed."""

    def setUp(self):
        self.replies = []
        cols = ["c0", "c1", "c2"]
        reader = ("token", "user", 0)
        self.tenant = tenant = cap.Tenant(
            lambda *args, **more: self.replies.pop(0),
            ("rw", "writer", 0),
            ("mgmt", "manager", 0),
            cols,
            [reader],
            5,
        )
        self.hits = []
        for n, col in enumerate(cols[:2]):
            path = f"{col}/{n}.txt"
            digest = cap.sha(cap.document(5, n))
            tenant.sources[path] = (f"source-{n}", digest)
            self.hits.append(
                {
                    "collection": col,
                    "source_id": f"source-{n}",
                    "source_path": path,
                    "source_content_hash": digest,
                    "chunk_id": f"chunk-{n}",
                    "text": cap.document(5, n).split(b"\n\n")[0].decode(),
                }
            )

    def envelope(self, *hits):
        return {
            "index_version": "one",
            "event_watermark": 0,
            "chunk_ids": [h["chunk_id"] for h in hits],
            "source_ids": [h["source_id"] for h in hits],
            "source_paths": [h["source_path"] for h in hits],
            "source_content_hashes": [h["source_content_hash"] for h in hits],
        }

    def test_a_search_with_a_bad_last_hit_leaves_no_citation(self):
        tenant, (first, _) = self.tenant, self.hits
        second = dict(first, chunk_id="chunk-9")
        bad = dict(second, text="another text")
        # Two hits of one document leave one citation: one for each document.
        for last, kept in ((bad, 0), (second, 1)):
            self.replies = [
                {"hits": [first, last], "envelope": self.envelope(first, last)}
            ]
            try:
                tenant.search(tenant.readers[0], "c0")
            except cap.Broken as e:
                self.assertEqual((str(e), kept), ("provenance", 0))
            self.assertEqual(len(tenant.cites), kept)

    def test_a_turn_with_a_wrong_completion_leaves_no_citation(self):
        tenant, hits = self.tenant, self.hits
        level = types.SimpleNamespace(
            fixture=types.SimpleNamespace(answer="Cedar"), used=lambda learned: None
        )
        slot = {"id": "s1", "actor": tenant.readers[0], "group": 0}
        for text, kept in (("Birch", 0), ("Cedar", 2)):
            self.replies = [
                {
                    "session_id": "s1",
                    "ordinal": 1,
                    "collections_searched": ["c0", "c1"],
                    "skipped": [],
                    "envelopes": [
                        {"collection": h["collection"], "envelope": self.envelope(h)}
                        for h in hits
                    ],
                    "hits": hits,
                    "completion": {"text": text, "model": "orchard"},
                }
            ]
            try:
                cap.Level.turn(level, tenant, slot, True)
            except cap.Broken as e:
                self.assertEqual((str(e), kept), ("answer", 0))
            self.assertEqual(len(tenant.cites), kept)


class AppendChecks(unittest.TestCase):
    """How each Server read for its appends decides whether a run can show
    its level."""

    def test_a_server_that_does_not_check_by_key_alone_shows_no_level(self):
        before = {"process": "a", "claims_checked": 1, **dict.fromkeys(cap.READS, 5)}
        for changed, reason in (
            ({"keyed": 9}, None),
            ({"keyed": 9, "whole": 6}, "other"),
            ({"equal": 9}, "other"),
            ({"different": 6}, "different"),
            ({}, "none"),
            ({"keyed": 9, "claims_checked": 0}, "unchecked"),
            ({"keyed": 9, "whole": None}, "unknown"),
            # Another process, with counts that alone would pass.
            ({"keyed": 9, "different": 0, "process": "b"}, "process"),
            ({"keyed": 9, "process": "b"}, "different"),
            # Without a name an earlier count is not one of this run.
            ({"keyed": 9, "process": None}, "process"),
        ):
            row = cap.append_checks(before, dict(before, **changed))
            self.assertEqual(
                cap.not_keyed(row), reason and cap.NOT_KEYED[reason], changed
            )
        # Two Servers, and both addresses answer for one after the windows.
        two = [before, dict(before, process="b")]
        read = [dict(state, keyed=9) for state in two]
        self.assertEqual(
            [cap.not_keyed(r) for r in cap.window_checks(two, read)], [None, None]
        )
        for row in cap.window_checks(two, [read[0], read[0]]):
            self.assertEqual((row["one_process"], row["keyed"]), (False, None))
        # Of one process a count cannot fall.
        with self.assertRaises(cap.Broken):
            cap.append_checks(before, dict(before, keyed=4))

    def test_a_read_that_differed_is_a_failed_assertion(self):
        run = Run(small(3, 1), reads_as="different")
        self.assertEqual(run.receipt["state"], "failed")
        self.assertEqual(run.receipt["objectives"]["failed_assertions"], "missed")
        self.assertEqual(run.exit, 1)
        self.assertEqual(
            [(e["server"], e["reason"]) for e in run.named(what="server")],
            [(1, cap.NOT_KEYED["different"])],
        )

    def test_a_server_that_was_replaced_fails_the_run(self):
        run = Run(small(3, 1), replaced=True)
        self.assertEqual(run.receipt["objectives"]["failed_assertions"], "missed")
        self.assertEqual(run.exit, 1)
        self.assertEqual(
            [(e["server"], e["reason"]) for e in run.named(what="server")],
            [(1, cap.NOT_KEYED["process"])],
        )

    def test_every_server_is_counted_and_each_is_named_once(self):
        one = {"signals": {"a": 1}, "load_shed_total": 2}
        two = {"signals": {"a": 3, "b": 1}, "load_shed_total": 5}
        self.assertEqual(
            cap.added([one, two]),
            {"signals": {"a": 4, "b": 1}, "load_shed_total": 7},
        )
        self.assertEqual(one["signals"], {"a": 1})
        # A level: one address for each Server of the run, each another process.
        pair = {"variant": "servers-2"}
        for case, states, refused in (
            ({}, ["a"], False),
            (pair, ["a", "b"], False),
            (pair, ["a", "a"], True),
            (pair, ["a"], True),
            ({}, ["a", "b"], True),
        ):
            with patch.object(
                cap, "append_state", side_effect=[{"process": p} for p in states]
            ):
                if refused:
                    with self.assertRaises(cap.Broken):
                        cap.one_each(case, states)
                else:
                    cap.one_each(case, states)
        args = types.SimpleNamespace(ops="http://127.0.0.1:9090", allow_host=None)
        self.assertEqual(len(cap.ops_targets(args)), 1)
        args.ops = [args.ops, "http://127.0.0.1:9091"]
        self.assertEqual(len(cap.ops_targets(args)), 2)
        args.ops[1] = args.ops[0]
        with self.assertRaises(cap.Broken):
            cap.ops_targets(args)


class Loss(unittest.TestCase):
    def run_with_record(self, **faults):
        """A short run with a loss whose record says that the machine was lost
        one second into the sustained window and that the repair has ended."""
        case = dict(small(10, 3), loss=True)
        with tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / "loss.json"
            began = []
            offer, read = cap.offer_mix, cap.loss_record

            def offered(*args, **kwargs):
                began.append(time.time())
                return offer(*args, **kwargs)

            def written_then_read(path, wait):
                marks = dict.fromkeys(
                    ("lost_utc", "returned_utc", "repaired_utc"),
                    cap.utc(began[0] + 1),
                )
                path.write_text(json.dumps(marks))
                return read(path, wait)

            with (
                patch.object(cap, "offer_mix", offered),
                patch.object(cap, "loss_record", written_then_read),
            ):
                return Run(case, loss={"record": file, "wait": 0}, **faults)

    def test_what_the_windows_wrote_is_read_back_by_identity(self):
        run = self.run_with_record(fail_append=2, vanished_append=3)
        held = run.receipt["loss"]
        appends, documents = held["appends"], held["documents"]
        # Eleven appends in the windows: one got no reply and is absent, one
        # was acknowledged and is gone.
        self.assertEqual((appends["unanswered"], appends["unanswered_present"]), (1, 0))
        self.assertEqual(appends["acknowledged"], 10)
        self.assertEqual((appends["read_back"], len(appends["missing"])), (9, 1))
        self.assertEqual(appends["wrong"], [])
        self.assertEqual(held["conditions"]["read_back"], "not met")
        self.assertEqual(held["verdict"], "not passed")
        self.assertEqual(held["last_failure"]["search"], "no failure")
        self.assertIn(held["last_failure"]["append"]["phase"], ("sustained", "peak"))
        self.assertEqual(documents["accepted"], documents["read_back"])
        self.assertEqual(documents["unanswered"], [])
        # The counts of every ten seconds hold each planned request once.
        for phase in ("sustained", "peak"):
            every = run.receipt["phases"][phase]["every_10_s"]
            for kind, counts in every.items():
                planned = run.receipt["level"]["windows"][phase][kind]["planned"]
                self.assertEqual(sum(counts["planned"]), planned)
                self.assertEqual(
                    sum(counts["started"]) + sum(counts["not_started"]), planned
                )

    def test_a_loss_without_its_record_stays_open(self):
        case = dict(small(10, 3), loss=True)
        with tempfile.TemporaryDirectory() as folder:
            run = Run(case, loss={"record": Path(folder) / "none.json", "wait": 0})
        held = run.receipt["loss"]
        self.assertIsNone(held["record"])
        self.assertEqual(held["conditions"]["load_kept_up"], "open")
        # Read back before any repair was recorded, so it settles nothing.
        self.assertEqual(held["conditions"]["read_back"], "open")
        self.assertIn(held["verdict"], ("open", "not passed"))

    def test_an_unreadable_record_and_other_bytes_are_said_for_their_item(self):
        # The eleven originals and 162 fact reads of the run come before those
        # of the reading back: the next original has other bytes, and the next
        # fact read of it gets no audit record.
        run = self.run_with_record(damaged_original=12, unrecorded_read=163)
        held = run.receipt["loss"]
        self.assertTrue(held["read_back_complete"])
        self.assertEqual(len(held["documents"]["wrong"]), 1)
        self.assertEqual(held["documents"]["wrong"][0]["tenant_name"], "tenant0")
        self.assertEqual(held["read_back_without_audit"], 1)
        self.assertEqual(held["conditions"]["read_back"], "not met")
        # The reading back changes no grade of the windows.
        self.assertEqual(run.receipt["objectives"]["lost_audit"], "met")
        self.assertEqual(run.receipt["state"], "complete")

    def test_an_unread_lineage_keeps_its_identities_and_counts_stop_before(self):
        # From the first fact read of the reading back, the 163rd, the Server
        # says that it dropped a record, and it refuses that one read.
        held_at_entry, reading = [], cap.read_back

        def entered(level, held):
            held_at_entry.extend(level.client.last_samples)
            return reading(level, held)

        with patch.object(cap, "read_back", entered):
            run = self.run_with_record(refused_read=163, dropped_from_read=163)
        # Each Server was sampled before the first of these reads.
        ((counts, process),) = held_at_entry
        self.assertEqual(counts["interactions_dropped_total"], 0)
        self.assertIn("munarium_process_info", process)
        held = run.receipt["loss"]
        appends = held["appends"]
        (unread,) = appends["unread"]
        self.assertEqual(len(unread["acknowledged"]), len(dict(unread["acknowledged"])))
        self.assertGreater(len(unread["acknowledged"]), 0)
        self.assertEqual(
            appends["read_back"] + len(unread["acknowledged"]), appends["acknowledged"]
        )
        self.assertEqual(unread["unanswered"], [])
        self.assertIn("unread lineage", " ".join(held["left_to_the_script"]))
        self.assertEqual(held["conditions"]["read_back"], "open")

    def test_the_audit_of_a_run_is_judged_by_the_sample_it_holds(self):
        clean = {"signals": {}}
        clean["interactions_dropped_total"] = 0
        clean["interactions_insert_failures_total"] = 0
        dropped = dict(clean, interactions_dropped_total=1)
        args = types.SimpleNamespace(
            target="http://127.0.0.1:1",
            ops="http://127.0.0.1:2",
            allow_host=[],
            server_sha256="0",
            cache="cold",
            cpus=1,
            memory_mib=1,
            postgres="16",
        )
        creds = [{"rw": f"r{i}", "mgmt": f"m{i}"} for i in range(2)]
        case = {"name": "smoke", "tenants": 1, "loss": True}

        def run(held):
            # A later sample would show a record dropped by the same process.
            later = iter([(clean, "p"), (dropped, "p")])
            data = {"checks": {}}

            def scenario(case, tenants, foreign, fixture, data, client):
                client.last_samples = held

            def prepare(case, creds, client, fixture, data):
                data["prefix"] = "orchard"
                return []

            with (
                patch.object(cap, "sample", lambda origin: next(later)),
                patch.object(cap.Client, "call", return_value={"version": "1"}),
                patch.object(cap.Client, "drain"),
            ):
                cap.execute(
                    case,
                    args,
                    data,
                    credentials=creds,
                    scenario=scenario,
                    prepare=prepare,
                )
            return data

        self.assertEqual(run([(clean, "p")])["counters_after"], clean)
        with self.assertRaises(cap.Broken):
            run([])

    def test_the_verdict_needs_its_evidence(self):
        def verdict(late_due=None, missing=(), **other):
            rows = [
                {"phase": phase, "kind": "search", "due_s": due, "outcome": "completed"}
                for phase, due in (("sustained", 1), ("sustained", 16), ("peak", 1))
            ]
            if late_due is not None:
                rows.append(dict(rows[1], due_s=late_due, outcome="not_started"))
            data = {
                "state": "complete",
                "raw": rows,
                "phases": {
                    "sustained": {"started_s": 1007, "seconds": 20},
                    "peak": {"started_s": 1027, "seconds": 10},
                },
                "loss": {
                    "record": {"lost_utc": "x"},
                    "times": {"lost_utc": 1022},
                    "read_back_complete": True,
                    "appends": {"missing": [], "wrong": [], "unread": []},
                    "documents": {
                        key: [] for key in ("wrong", "unread", "listed", "unanswered")
                    },
                },
            }
            data["loss"].update(other)
            cap.loss_verdict({}, data, list(missing))
            return data["loss"]

        # Everything that the runner can see is in order: still not "passed".
        self.assertEqual(set(verdict()["conditions"].values()), {"met"})
        self.assertEqual(verdict()["verdict"], "open")
        # The loss fell 15 s into the window: its ten seconds begin at 10 s of
        # the window, not of the clock.
        self.assertEqual(verdict(late_due=12)["conditions"]["load_kept_up"], "not met")
        self.assertEqual(verdict(late_due=9)["conditions"]["load_kept_up"], "met")
        gone = {"missing": [["v0", 2, "k"]], "wrong": [], "unread": []}
        self.assertEqual(verdict(appends=gone)["conditions"]["read_back"], "not met")
        # Read before a repair was recorded, the same settles nothing.
        early = verdict(appends=gone, record=None)
        self.assertEqual(early["conditions"]["read_back"], "open")
        self.assertEqual(
            verdict(read_back_without_audit=1)["conditions"]["read_back"], "not met"
        )
        # A process that took the place of another must have dropped nothing.
        counted = dict.fromkeys(
            ("interactions_dropped_total", "interactions_insert_failures_total"), 2
        )
        cap.check_loss(counted, counted)
        with self.assertRaises(cap.Broken):
            cap.check_loss(counted, counted, replaced=True)
        left_out = {"phase": "peak", "kind": "append", "what": "kind"}
        # Nor does a run with the words of the worst case say anything of the
        # peak, also when a time of the peak is missed.
        worst = {"what": "queries", "reason": cap.WORST_WORDS}
        slow = {"phase": "peak", "kind": "search", "what": "time"}
        for entries in ([left_out], [worst], [slow, worst]):
            conditions = verdict(missing=entries)["conditions"]
            self.assertEqual(conditions["peak_meets_objectives"], "open")
        self.assertEqual(
            verdict(missing=[slow])["conditions"]["peak_meets_objectives"], "not met"
        )

    def test_the_level_states_its_own_number_of_servers(self):
        case = small(10, 3)
        self.assertEqual(cap.servers(case), 1)
        self.assertEqual(cap.servers(dict(case, servers=3)), 3)
        self.assertEqual(cap.servers(dict(case, servers=3, variant="servers-2")), 2)


class Words(unittest.TestCase):
    def test_the_seed_fixes_the_words_in_the_shares_of_the_case(self):
        def drawn(seed, count):
            level = types.SimpleNamespace(
                case={"seed": seed, "query_mix": small(10, 3)["query_mix"]},
                client=types.SimpleNamespace(local=types.SimpleNamespace()),
                held=[{"c0": [1, 2, 3]}],
                tenants=[types.SimpleNamespace(seed=seed)],
            )
            rows = []
            for n in range(count):
                text = cap.Level.words_of(level, "search", 0, n, ["c0"])
                rows.append((level.client.local.words, text))
            return rows

        rows = drawn(7, 100)
        self.assertEqual(
            Counter(kind for kind, _ in rows), {"rare": 50, "tenth": 40, "common": 10}
        )
        self.assertEqual(rows, drawn(7, 100))
        self.assertNotEqual(rows, drawn(8, 100))
        for kind, text in rows:
            # Every form names one document by its folio and route.
            number = int(re.search(r"(\d{6}) [0-9a-f]{64}$", text)[1])
            self.assertIn(number, (1, 2, 3))
            full = cap.words(7, number)
            rare = full.removeprefix("folio ")
            if kind == "tenth":
                self.assertRegex(text, rf"^\d {rare}$")
            else:
                self.assertEqual(text, {"rare": rare, "common": full}[kind])

    def test_only_documents_of_the_build_are_named(self):
        # 7 was uploaded after the build, by a run on the same fixture.
        sources = dict.fromkeys(("c0/2.docx", "c0/7.docx"))
        level = types.SimpleNamespace(
            case={"documents": 3},
            tenants=[types.SimpleNamespace(cols=["c0"], sources=sources)],
        )
        cap.Level.hold(level)
        self.assertEqual(level.held, [{"c0": [2]}])

    def test_the_words_of_one_document_must_find_it(self):
        def level(found):
            tenant = types.SimpleNamespace(
                cols=["c0", "private"],
                learned=[],
                seed=7,
                readers=[(None, "u", 0)],
                manager=("m", "m", 0),
                reader=lambda uid, life: ("token", uid, 0),
                path=lambda col, n: f"{col}/{n}.docx",
                call=lambda actor, path, body: {"hits": [{"source_path": found}]},
            )
            return types.SimpleNamespace(
                tenants=[tenant],
                held=[{"c0": [4]}],
                client=types.SimpleNamespace(drain=lambda actor: None),
            )

        cap.Level.find_named(level("c0/4.docx"))
        with self.assertRaisesRegex(cap.Broken, "answer"):
            cap.Level.find_named(level("c0/5.docx"))

    def test_the_windows_ask_for_the_mixture_and_the_receipt_says_so(self):
        run = Run(small(10, 3))
        asked = run.receipt["level"]["words"]
        self.assertEqual((asked["queries"], asked["basis"]), ("mix", "assumed"))
        self.assertEqual(asked["mix_per_cent"], small(10, 3)["query_mix"])
        for kind in ("search", "turn_retrieval", "turn_answer"):
            rows = run.rows(kind=kind)
            self.assertTrue(rows and all(r["words"] in cap.WORD_KINDS for r in rows))
            seen = asked["windows"]["sustained"][kind]
            self.assertEqual(
                sum(stats["completed"] for stats in seen.values()),
                len(run.rows(kind=kind, phase="sustained")),
            )
        # A search of a window names a document of the collection that it asks.
        named = 0
        for col, text in run.server.asked:
            found = re.search(r"(\d{6}) [0-9a-f]{64}$", text)
            if col and found and not text.startswith("folio "):
                numbers = [row[0] for row in run.server.documents[col]]
                self.assertIn(int(found[1]), numbers)
                named += 1
        self.assertGreater(named, 0)

    def test_the_words_of_every_passage_are_reported_and_decide_nothing(self):
        run = Run(dict(small(10, 3), queries="common"))
        level = run.receipt["level"]
        self.assertEqual({r["words"] for r in run.rows(kind="search")}, {"every"})
        self.assertFalse(level["shown"])
        self.assertIn(
            {"what": "queries", "reason": cap.WORST_WORDS}, level["not_reached"]
        )
        self.assertEqual(run.receipt["state"], "complete")


class ShortRuns(unittest.TestCase):
    def test_counts_equal_what_the_stand_in_answered(self):
        case = small(10, 3)
        run = Run(case)
        receipt, server = run.receipt, run.server
        self.assertEqual((run.exit, receipt["state"]), (0, "complete"))
        self.assertEqual(receipt["capacity_statement"], cap.STATEMENT)
        self.assertIsNone(receipt["capacity_number"])
        level = receipt["level"]
        self.assertFalse(level["shown"])
        expected = {
            "sustained": dict(
                zip(cap.KINDS, (4, 3, 13, 7, 40, 100, 7, 10, 1, 15)),
            ),
            "peak": dict(zip(cap.KINDS, (2, 1, 7, 4, 24, 60, 4, 6, 0, 9))),
        }
        for phase, counts in expected.items():
            for kind, planned in counts.items():
                stats = level["windows"][phase][kind]
                with self.subTest(phase=phase, kind=kind):
                    self.assertEqual(stats["planned"], planned)
                    self.assertEqual(stats["offered"], planned)
                    self.assertEqual(stats["succeeded"], planned)
                    self.assertEqual(stats["completed"], planned)
        # Each row made exactly the requests the stand-in logged as answered.
        proof = run.levels[0].proof
        made = [request for row in receipt["raw"] for _, request in proof[row["id"]]]
        self.assertEqual(len(made), len(set(made)))
        self.assertTrue(all(server.log[request][1] == 200 for request in made))
        self.assertEqual(
            server.seen,
            # Three searches more than the windows hold, before the windows:
            # one for each of the two documents that all users may read, and one
            # for the words of a document of the collection without learned
            # vectors.
            {
                "search": 67,
                "append": 11,
                # Two reads more as well: after the build, one for each
                # lineage.
                "read": 162,
                "turn": 10,
                "original": 11,
                "compute": 16,
                # The build of learned vectors and the one in the sustained
                # window, and the searches that they answered.
                "learned": 2,
                "taught": 33,
            },
        )
        # Records of one instant fall on two pages, and some are not ours.
        self.assertGreater(len(server.records), 400)
        self.assertTrue(any("request_id" not in r for r in server.records))
        for phase, seconds in (("sustained", 10), ("peak", 3)):
            self.assertGreaterEqual(receipt["phases"][phase]["seconds"], seconds)
            self.assertGreaterEqual(receipt["phases"][phase]["drain_seconds"], 0)
        learned = receipt["fixture"].pop("vectors")
        self.assertEqual((learned["collections"], learned["passages"]), (1, 10))
        self.assertEqual(
            receipt["fixture"],
            {"largest_collection": 10, "largest_lineage": 10, "writers": 1},
        )
        self.assertEqual(
            receipt["objectives"],
            {
                "success_per_mille": "met",
                "light_p95_ms": "not measured",
                "search_p95_ms": "not measured",
                "write_p95_ms": "not measured",
                "lost_audit": "met",
                "failed_assertions": "met",
            },
        )
        self.assertEqual(receipt["answered_without_audit"], 0)
        # What was not reached is named, item by item.
        # In the mix a kind is left out for its own reason: no request for
        # it yet, or a rate that gives no whole request in the window.
        self.assertEqual(
            [
                (e["phase"], e["reason"])
                for e in run.named(what="kind", kind="document")
            ],
            [("peak", "the rate gives less than one request in the window")],
        )
        self.assertFalse(run.named(kind="code_mode"))
        self.assertEqual(
            [e["variant"] for e in run.named(what="variant")], list(cap.VARIANTS)
        )
        self.assertEqual(len(run.named(what="fixture")), 1)
        # Every append of the two windows, and none of the build, was checked
        # by key, so nothing about the Server keeps the run from its level.
        self.assertEqual(
            receipt["append_checks"],
            [
                {
                    "one_process": True,
                    "claims_checked": True,
                    "keyed": 11,
                    "whole": 0,
                    "equal": 0,
                    "different": 0,
                }
            ],
        )
        self.assertFalse(run.named(what="server"))
        self.assertTrue(run.named(what="duration"))
        for what in ("rate", "not started", "unavailable", "size"):
            self.assertFalse(run.named(what=what), what)
        self.assertEqual(receipt["unoffered"], 0)

    def test_a_variant_run_is_named_and_is_not_the_level(self):
        run = Run(small(3, 1, variant="only-search"))
        receipt, server = run.receipt, run.server
        self.assertEqual((run.exit, receipt["state"]), (0, "complete"))
        self.assertEqual(receipt["level"]["variant"], "only-search")
        self.assertFalse(receipt["level"]["shown"])
        # Only searches were sent, at the rate of the level.
        self.assertEqual({r["kind"] for r in receipt["raw"]}, {"search"})
        self.assertEqual(len(receipt["raw"]), 12 + 8)
        self.assertEqual(
            server.seen,
            # The two reads are those of the lineages after the build, and one
            # search asks for the words of a document before the windows. Half of
            # the searches go to the collection with learned vectors, which is
            # built with the fixture and once more in the sustained window.
            dict.fromkeys(server.seen, 0)
            | {"search": 21, "read": 2, "learned": 2, "taught": 10},
        )
        named = {e["variant"]: e for e in run.named(what="variant")}
        self.assertEqual(list(named), list(cap.VARIANTS))
        mine = named.pop("each kind alone")
        self.assertEqual(
            (mine["reason"], mine["run"]), ("one run of it", "only-search")
        )
        self.assertNotIn("setting", mine)
        self.assertEqual({e["reason"] for e in named.values()}, {"not run"})
        # In each window every other kind is outside the run, Code Mode too.
        others = run.named(what="kind", reason="not part of this run")
        self.assertEqual(len(run.named(what="kind")), len(others))
        for phase in ("sustained", "peak"):
            self.assertEqual(
                {e["kind"] for e in others if e["phase"] == phase},
                set(cap.KINDS) - {"search"},
            )
        self.assertTrue(run.named(what="run", reason="a variant run is not the level"))

    def test_a_declared_run_says_that_the_runner_did_not_check_it(self):
        run = Run(small(3, 1, variant="quota-off"))
        receipt = run.receipt
        self.assertEqual((run.exit, receipt["level"]["variant"]), (0, "quota-off"))
        named = {e["variant"]: e for e in run.named(what="variant")}
        mine = named["request quota on and off"]
        self.assertEqual(
            (mine["reason"], mine["run"], mine["setting"]),
            ("one run of it", "quota-off", cap.DECLARED),
        )
        self.assertFalse(receipt["level"]["shown"])
        # The mix is the level's own.
        self.assertGreater(len({r["kind"] for r in receipt["raw"]}), 5)

    def test_a_servers_run_claims_the_check_of_the_number_only_when_it_ran(self):
        # This harness does not go through the setup, as a run that ended
        # before it: the receipt must not say that the number was checked.
        # Nor may it for a setup that found another number.
        for settings, text in (
            (None, cap.UNCHECKED),
            ([{"replicas": 1}], cap.UNCHECKED),
            ([{"replicas": 2}], cap.CONFIGURED),
        ):
            with self.subTest(settings=settings):
                run = Run(small(2, 1, variant="servers-2"), settings=settings)
                named = {e["variant"]: e for e in run.named(what="variant")}
                mine = named["1, 2, 4 and 8 Servers"]
                self.assertEqual((mine["run"], mine["setting"]), ("servers-2", text))

    def test_refusals_errors_and_a_missing_record_are_not_successes(self):
        case = small(4, 2, tenants=2)
        run = Run(
            case, refuse_search=7, fail_append=2, unrecorded_read=30, pending_read=31
        )
        receipt, server = run.receipt, run.server
        self.assertEqual((run.exit, receipt["failure"]), (1, "audit"))
        self.assertEqual(receipt["objectives"]["lost_audit"], "missed")
        # One answer has no record, and one has only an admission without a result.
        self.assertEqual(receipt["answered_without_audit"], 2)
        self.assertFalse(receipt["level"]["shown"])
        searches = run.rows(kind="search")
        refused = [r for r in searches if r["outcome"] == "refused"]
        self.assertEqual(len(searches), 16 + 16)
        self.assertEqual(len(refused), server.refused)
        # Every seventh search is refused; six were sent before the windows.
        self.assertEqual(server.refused, (6 + 32) // 7)
        failed = [r for r in run.rows(kind="append") if r["outcome"] == "failed"]
        self.assertEqual([r["status"] for r in failed], [500])
        self.assertTrue(failed[0]["audited"])
        reads = run.rows(kind="fact_read")
        self.assertEqual([r["outcome"] for r in reads], ["completed"] * len(reads))
        self.assertEqual(sum(not r["audited"] for r in reads), 2)
        windows = receipt["level"]["windows"]
        total = {
            kind: sum(windows[p][kind]["succeeded"] for p in windows)
            for kind in ("search", "append", "fact_read")
        }
        self.assertEqual(
            total,
            {
                "search": len(searches) - 5,
                "append": len(run.rows(kind="append")) - 1,
                "fact_read": len(reads) - 2,
            },
        )
        self.assertEqual(
            {e["kind"] for e in run.named(what="rate")},
            {"search", "append", "fact_read"},
        )
        # Both tenants were served, the hot one more.
        self.assertGreater(len(run.rows(tenant=0)), len(run.rows(tenant=1)))
        self.assertTrue(run.rows(tenant=1))
        self.assertTrue(run.named(what="run"))

    def test_a_reply_for_another_session_or_with_a_foreign_fact_fails(self):
        run = Run(small(3, 1), wrong_session=1, foreign_fact=3)
        receipt = run.receipt
        self.assertEqual((run.exit, receipt["state"]), (1, "failed"))
        self.assertEqual(receipt["objectives"]["failed_assertions"], "missed")
        wrong = {r["kind"]: r for r in receipt["raw"] if "rule" in r}
        self.assertEqual(
            {kind: r["rule"] for kind, r in wrong.items()},
            {"turn_answer": "session", "fact_read": "facts"},
        )
        self.assertIn(receipt["failure"], ("session", "facts"))
        self.assertEqual({r["outcome"] for r in wrong.values()}, {"failed"})
        windows = receipt["level"]["windows"]["sustained"]
        self.assertEqual(windows["turn_answer"]["succeeded"], 0)
        self.assertEqual(
            windows["fact_read"]["succeeded"], windows["fact_read"]["planned"] - 1
        )

    def test_an_original_with_other_bytes_than_the_cited_document_fails(self):
        # The second has one other byte. The third has the right bytes and the
        # right digest, its record is found, and its status is 206 for a whole
        # original.
        run = Run(small(3, 1), damaged_original=2, partial_original=3)
        receipt = run.receipt
        self.assertEqual((run.exit, receipt["failure"]), (1, "original"))
        wrong = [r for r in run.rows(kind="original") if "rule" in r]
        self.assertEqual(
            [(r["rule"], r["outcome"], r["audited"]) for r in wrong],
            [("original", "failed", True)] * 2,
        )
        self.assertIn(206, [status for _, status in run.server.log.values()])
        windows = receipt["level"]["windows"]
        self.assertEqual(
            sum(windows[p]["original"]["succeeded"] for p in windows),
            len(run.rows(kind="original")) - 2,
        )
        self.assertTrue(run.named(what="rate", kind="original"))

    def test_a_code_mode_run_with_another_result_fails(self):
        run = Run(small(3, 1), wrong_result=2)
        receipt = run.receipt
        self.assertEqual((run.exit, receipt["failure"]), (1, "compute"))
        runs = run.rows(kind="code_mode")
        wrong = [r for r in runs if "rule" in r]
        self.assertEqual(
            [(r["rule"], r["outcome"]) for r in wrong], [("compute", "failed")]
        )
        windows = receipt["level"]["windows"]
        self.assertEqual(
            sum(windows[p]["code_mode"]["succeeded"] for p in windows), len(runs) - 1
        )

    def test_a_reply_to_another_call_is_not_a_code_mode_run(self):
        # The result and its digests are right; the reply names another call,
        # or the call by a value that only compares equal to its number.
        for number in (2, True, 1.0, "1"):
            with self.subTest(number=number):
                run = Run(small(3, 1), other_reply=(2, number))
                self.assertEqual((run.exit, run.receipt["failure"]), (1, "compute"))
                wrong = [r for r in run.rows(kind="code_mode") if "rule" in r]
                self.assertEqual(
                    [(r["rule"], r["outcome"]) for r in wrong], [("compute", "failed")]
                )

    def test_a_reply_that_is_no_answer_fails_with_a_receipt(self):
        # A list in place of the reply, of the refusal or of its slug, and a
        # flag that is no truth value.
        for kind in ("list", "content", "meta", "flag"):
            with self.subTest(kind=kind):
                run = Run(small(3, 1), odd_reply=(2, kind))
                self.assertEqual((run.exit, run.receipt["failure"]), (1, "compute"))
                wrong = [r for r in run.rows(kind="code_mode") if "rule" in r]
                self.assertEqual(
                    [(r["rule"], r["outcome"]) for r in wrong], [("compute", "failed")]
                )

    def test_a_refusal_of_the_tool_is_a_refusal_and_not_a_success(self):
        # The queue refuses inside a good answer: HTTP 200, the refusal 503,
        # and the tool's record carries 503.
        run = Run(small(3, 1), busy_worker=2)
        receipt = run.receipt
        self.assertNotIn("failure", receipt)
        self.assertEqual(receipt["objectives"]["lost_audit"], "met")
        runs = run.rows(kind="code_mode")
        refused = [r for r in runs if r["outcome"] == "refused"]
        self.assertEqual(
            [(r["status"], r["slug"]) for r in refused], [(503, "overloaded")]
        )
        self.assertTrue(refused[0]["audited"])
        # It has its record, so it is no refusal before the record.
        self.assertFalse(run.client.early)
        self.assertEqual(run.server.seen["compute"], len(runs))
        windows = receipt["level"]["windows"]
        self.assertEqual(
            sum(windows[p]["code_mode"]["succeeded"] for p in windows), len(runs) - 1
        )
        self.assertTrue(run.named(what="rate", kind="code_mode"))

    def test_a_refusal_of_the_tool_recorded_as_done_fails(self):
        run = Run(small(3, 1), busy_worker=2, busy_record=200)
        self.assertEqual((run.exit, run.receipt["failure"]), (1, "audit"))

    def test_a_refusal_before_the_record_needs_no_record(self):
        # A Server that puts a request ID on every answer refuses a search
        # before it writes a record. The refusal is counted, not audited, and
        # nothing is lost.
        run = Run(small(4, 2), refuse_search=5, refusal_ids=True)
        receipt = run.receipt
        self.assertNotIn("failure", receipt)
        self.assertEqual(receipt["objectives"]["lost_audit"], "met")
        self.assertEqual(receipt["answered_without_audit"], 0)
        refused = run.rows(kind="search", outcome="refused")
        self.assertEqual(len(refused), run.server.refused)
        self.assertTrue(refused)
        self.assertEqual({r["audited"] for r in refused}, {False})
        # Counted as refusals before the record once the pages were read.
        count = {"overloaded": len(refused)}
        self.assertEqual((run.client.early, run.client.bare), (count, count))

    def test_a_refusal_at_the_door_with_another_record_fails(self):
        run = Run(small(4, 2), refuse_search=5, refusal_ids="other")
        self.assertEqual((run.exit, run.receipt["failure"]), (1, "audit"))
        self.assertFalse(run.client.bare)

    def test_a_refusal_without_a_request_id_is_counted_at_once(self):
        run = Run(small(4, 2), refuse_search=5)
        self.assertNotIn("failure", run.receipt)
        refused = run.rows(kind="search", outcome="refused")
        self.assertEqual(run.client.early, {"overloaded": len(refused)})
        self.assertFalse(run.client.bare)

    def test_another_failure_of_the_first_code_mode_call_ends_the_run(self):
        # The table is not found: that does not say that Code Mode is off.
        run = Run(small(3, 1), no_code_mode="evidence")
        self.assertEqual(
            (run.exit, run.receipt["failure"], run.receipt["status"]), (1, "http", 404)
        )
        self.assertFalse(run.rows(kind="code_mode"))

    def test_code_mode_that_is_not_offered_is_not_sent_and_misses_the_rate(self):
        # A Server without the endpoint answers 404. One with it refuses the
        # set at the endpoint and the switch inside a good answer. All three
        # have a request ID and no record.
        for reason, how in (
            ("Code Mode is not offered to the tenant", {"no_code_mode": "endpoint"}),
            ("Code Mode is not offered to the tenant", {"no_code_mode": "set"}),
            ("Code Mode is not offered to the tenant", {"no_code_mode": "switch"}),
            ("the tenant's name was not given", {"named": False}),
        ):
            with self.subTest(reason=reason, how=how):
                run = Run(small(3, 1), **how)
                receipt = run.receipt
                # The mix was not carried, so the run misses its rate. Nothing
                # else failed: no check of content and no audit record.
                self.assertEqual((run.exit, receipt["state"]), (1, "failed"))
                self.assertNotIn("failure", receipt)
                goals = receipt["objectives"]
                self.assertEqual(goals["success_per_mille"], "missed")
                self.assertEqual(goals["failed_assertions"], "met")
                self.assertEqual(goals["lost_audit"], "met")
                self.assertEqual(
                    {e["kind"] for e in run.named(what="rate")}, {"code_mode"}
                )
                runs = run.rows(kind="code_mode")
                self.assertEqual({r.get("unavailable") for r in runs}, {reason})
                self.assertEqual(run.server.seen["compute"], 0)
                self.assertEqual(
                    len(run.named(what="unavailable", kind="code_mode")), 2
                )
                self.assertFalse(receipt["level"]["shown"])
                # The other kinds were sent and counted as before.
                originals = run.rows(kind="original", outcome="completed")
                self.assertEqual(run.server.seen["original"], len(originals))
                self.assertTrue(originals)

    def test_the_originals_of_a_run_are_spread_over_the_documents(self):
        # Four documents in each of the two collections that all users may
        # read; the mix itself only ever finds the first of each.
        run = Run(small(10, 3), documents=4)
        receipt = run.receipt
        self.assertEqual((run.exit, receipt["state"]), (0, "complete"))
        originals = run.rows(kind="original")
        self.assertEqual(len(originals), 7 + 4)
        self.assertEqual(receipt["originals"], {"cited": 8, "opened": 8})
        paths = [p for p, status in run.server.log.values() if "/originals/" in p]
        self.assertEqual((len(paths), len(set(paths))), (11, 8))
        # The searches that gave the citations are outside the windows, as is
        # the one for the words of a document.
        self.assertEqual(run.server.seen["search"], len(run.rows(kind="search")) + 9)

    def test_an_original_without_a_citation_is_not_started(self):
        level = cap.Level.__new__(cap.Level)
        level.tenants = [type("T", (), {"cites": []})()]
        with self.assertRaises(cap.Unstarted):
            level.take("original", 0, 0, 0)


if __name__ == "__main__":
    unittest.main()
