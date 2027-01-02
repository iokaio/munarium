# SPDX-License-Identifier: Apache-2.0
"""Server limit profiles for capacity_suite. All sizes come from Server."""

import contextlib
import http.client
import platform
import re
import threading
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from time import monotonic as clock

import capacity as cap
from capacity import require

OPEN = {
    "114": "evidence upload deadlines require the full profile",
    "0127": "bulk manifest in parts",
    "0128": "adoption of larger defaults",
}
CASES = {}


def cases(names, action, slug=None, status=None, *, reason=None):
    for name in names.split():
        require(name not in CASES and bool(slug or reason), "invalid case " + name)
        CASES[name] = {
            "action": action,
            "slug": slug,
            "status": status,
            "reason": reason,
        }


# The action describes what to vary. It does not assert that a run did so.
cases("request.small_bytes", "application grant JSON", "invalid-input", 413)
cases("request.working_bytes", "unmatched route body", "invalid-input", 413)
cases("request.bytes", "ordinary JSON", "invalid-input", 413)
cases("upload.bytes", "POST ingest", "invalid-input", 413)
cases("document.bytes", "PUT source to a file or object store", "invalid-input", 413)
cases(
    "upload.batch_files upload.bulk_documents",
    "batch or manifest length",
    "invalid-input",
    400,
)
cases("upload.bulk_session_documents", "multipart manifest", "invalid-input", 400)
cases(
    "quota.ingested_bytes_per_day quota.stored_bytes quota.requests_per_minute",
    "consume tenant allowance",
    "quota-exceeded",
    429,
    reason="explicit quota, maximum is signed storage width",
)
cases(
    "audit.memory_bytes download.disk_bytes request.memory_bytes requests.ordinary requests.heavy requests.plane",
    "exhaust effective admission budget",
    "overloaded",
    503,
    reason="no independent compiled maximum",
)
cases(
    "report.audit_bytes",
    "read an audit page with captured bodies",
    reason="deployment setting, whole rows continue on the next page, no refusal",
)
cases(
    "request.idle_seconds",
    "stop sending a JSON body for longer",
    "invalid-input",
    400,
    reason="deployment setting, no maximum",
)
cases("requests.reserve", "control slots", reason="derived from plane ceiling")
cases(
    "pdf.memory_bytes pdf.cpu_seconds pdf.wall_ms pdf.output_bytes build.spool_bytes database.connections",
    "deployment setting",
    reason="no independent compiled maximum",
)
cases(
    "document_intelligence.bytes",
    "paid extraction",
    reason="inactive without paid service",
)
cases(
    "pdf.workers build.parallel_sources build.preparation_bytes inference.calls mcp.whole_table_reads_timeout_secs certified.records",
    "start Server with setting",
    reason="startup validation, no HTTP slug",
)
cases(
    "ocr.pages workbook.cells workbook.text_bytes workbook.xls_bytes workbook.archive_bytes docx.xml_bytes",
    "extract document",
    reason="extractor reports a document outcome, not an HTTP refusal",
)
cases(
    "extraction.text_bytes extraction.coordinate_bytes",
    "cache entry",
    reason="oversize entry is not cached",
)
cases(
    "vocabulary.groups vocabulary.phrases vocabulary.bytes",
    "replace vocabulary",
    "invalid-input",
    400,
)
cases(
    "vocabulary.generated_groups vocabulary.sample_documents vocabulary.document_chars vocabulary.sample_chars",
    "write generation settings",
    "invalid-input",
    400,
)
cases("vocabulary.additions", "expand vocabulary", reason="truncated expansion")
cases(
    "embedding.cache_bytes evidence.cache_bytes validation.cache_bytes datastore.open_index_bytes",
    "fill the cache",
    reason="eviction, no independent compiled maximum",
)
cases("question.bytes", "search text", "invalid-input", 400)
cases("session.comparison_bytes", "multi-collection completion", "provider-error", 502)
cases(
    "session.comparison_pairs session.comparison_quote_bytes",
    "conflict checks",
    reason="skip extra or invalid proposals",
)
cases(
    "session.context_chars session.top_k session.candidate_n session.probe_candidates session.candidate_pool session.parallel_collections session.layer_deadline_ms session.collections",
    "validate runbook",
    reason="validation findings returned in the document",
)
cases("query.collections", "query collection list", "invalid-input", 400)
cases(
    "query.passages query.context_chars query.candidates query.parallel_indexes query.output_tokens",
    "collection query policy",
    "invalid-input",
    400,
)
cases("answer.sources answer.source_bytes", "supplied passages", "invalid-input", 400)
cases("answer.citations answer.bytes", "checked answer", "provider-error", 502)
cases(
    "tokens.turn_completion tokens.query_expansion tokens.complete_default tokens.healthai_probe tokens.hierarchy_classifier tokens.hierarchy_intent tokens.runbook_advisory tokens.authoring_assist",
    "tenant token settings",
    "invalid-input",
    400,
)
cases(
    "inference.rerank_candidates inference.rerank_document_bytes",
    "reranker settings",
    "invalid-input",
    400,
)
cases("evidence.request_bytes", "inline seal JSON", "invalid-input", 413)
cases("evidence.seal_bytes", "decoded inline seal", "result-too-large", 413)
cases("evidence.artifact_bytes", "declared artifact length", "invalid-input", 400)
cases(
    "evidence.grant_seconds",
    "use expired upload grant",
    "evidence-grant-invalid",
    403,
    reason="fixed lifetime, not caller supplied",
)
cases(
    "evidence.upload_idle_seconds evidence.upload_seconds",
    "upload deadline",
    "invalid-input",
    400,
    reason=OPEN["114"],
)
cases(
    "evidence.accesses evidence.rows report.rows report.endpoints console.list console.audit_rows search.top_k",
    "read page",
    reason="page size clamps to the supported range",
)
cases(
    "token.ttl_seconds",
    "issue access token",
    reason="lifetime clamps to the supported range",
)
cases(
    "session.verification_retries",
    "validate runbook",
    reason="validation warning, the turn makes at most the maximum",
)
cases(
    "tokens.complete_request",
    "direct completion",
    reason="caller value without a compiled maximum",
)
cases("code_mode.program_bytes", "Code Mode program", reason="invalid-input tool error")
cases(
    "code_mode.table_rows code_mode.table_bytes",
    "Code Mode table",
    reason="evidence-not-computable tool error",
)
cases("code_mode.output_bytes", "Code Mode result", reason="program-limit tool error")
cases("mcp.output_bytes", "MCP response", "result-too-large", 413)
cases(
    "code_mode.connections",
    "Code Mode worker membership",
    reason="startup or control message refusal",
)
cases(
    "code_mode.queue_length code_mode.queue_tenant code_mode.token_runs code_mode.wait_ms",
    "Code Mode admission",
    reason="overloaded tool error",
)
cases(
    "mcp.input_bytes",
    "MCP request",
    reason="HTTP 413 with JSON-RPC invalid request (-32600), no problem slug",
)
cases(
    "mcp.collections mcp.list mcp.turns mcp.evidence_rows",
    "MCP tool arguments",
    "invalid-input",
    400,
)
cases("mcp.requests", "concurrent MCP requests", "overloaded", 503)
cases("mcp.whole_table_totals", "exact totals", reason="internal scheduler slot")
cases(
    "report.usage_rows report.console_rows report.list",
    "report page size",
    "invalid-input",
    400,
)
cases(
    "metadata_filter.values metadata_filter.value_bytes",
    "metadata filter",
    "invalid-input",
    400,
    reason="no independent compiled maximum",
)
cases("curation.records", "retention", reason="no independent compiled maximum")
cases(
    "curation.text_bytes curation.record_bytes", "submit feedback", "invalid-input", 400
)
cases(
    "certified.answer_bytes review.page review.reason_bytes",
    "review a candidate",
    "invalid-input",
    400,
)
cases(
    "evaluation.page",
    "read a page of evaluations or of an evaluation's questions",
    "invalid-input",
    400,
)
cases(
    "evaluation.questions",
    "upload a larger question file on the console",
    reason="console page names the limit (422), no problem slug or compiled maximum",
)
cases(
    "findings.dedup ledger.attempts",
    "internal loop",
    reason="internal read or retry bound",
)


def check_names(names):
    duplicates = {name for name, count in Counter(names).items() if count != 1}
    drift = duplicates | (set(names) ^ set(CASES))
    require(not drift, "limit inventory: " + ", ".join(sorted(drift)))


def snapshot():
    path = Path(__file__).parents[1] / "src/munarium-server/src/limits_snapshot.txt"
    rows = [line.split() for line in path.read_text(encoding="utf-8").splitlines()]
    check_names([r[0] for r in rows])
    return {
        name: {
            "unit": unit,
            "minimum": int(low),
            "default": int(default),
            "maximum": None if high == "none" else int(high),
        }
        for name, unit, low, default, high in rows
    }


def named_refusal(name, status, slug, detail):
    case = CASES[name]
    require(
        case["slug"]
        and (status, slug) == (case["status"], case["slug"])
        and re.search(r"(?<![\w.])" + re.escape(name) + r"(?![\w.])", detail),
        "wrong or unnamed refusal: " + name,
    )


def upgrade_defaults():
    """Read the two preserved profiles, rejecting an unfamiliar expression."""
    source = Path(__file__).parents[1] / "src/munarium-limits/src/lib.rs"
    rust = source.read_text(encoding="utf-8")
    names = dict(re.findall(r'^\s*(\w+), "([\w.]+)",', rust, re.MULTILINE))
    kept = {}
    for ident, expression in re.findall(r"\(Self::(\w+), false\) => (.+?),", rust):
        value = 1
        for term in expression.split("*"):
            value *= int(term.strip())
        kept[names[ident]] = value
    require(
        set(kept)
        == {k for k in CASES if k.startswith(("pdf.", "extraction.", "ocr."))},
        "unrecognized upgrade defaults",
    )
    return kept


def adoption_preview(server, compiled):
    """Exercise both operator previews, without accepting either proposal."""
    import json
    import subprocess

    def preview(switch, count):
        try:
            result = subprocess.run(
                [
                    str(server.exe),
                    "document-defaults",
                    "preview",
                    "--switch",
                    switch,
                    "--expected-replicas",
                    str(count),
                ],
                env=server.env,
                cwd=server.root,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                timeout=60,
                check=True,
            )
        except subprocess.SubprocessError as error:
            raise cap.Broken("document defaults preview failed") from error
        report = json.loads(result.stdout)
        effect = report["effect"]
        require(
            report["result"] == "preview"
            and effect["switch"] == switch
            and effect["environment"]
            == server.env["MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID"]
            and effect["expected"] == count
            and effect["live"] == 1
            and len(effect["replicas"]) == 1
            and isinstance(effect["refusals"], list)
            and effect["larger_cache"] is False
            and effect["larger_workers"] is False,
            "unexpected adoption state",
        )
        replica = effect["replicas"][0]
        require(
            replica["capable"] is True
            and replica["restart_required"] is False
            and replica["running_larger_cache"] is False
            and replica["running_larger_workers"] is False,
            "running adoption state differs",
        )
        return effect

    old = upgrade_defaults()
    extra = sum(
        compiled[k]["default"] - old[k]
        for k in ("extraction.text_bytes", "extraction.coordinate_bytes")
    )
    cache = preview("larger_cache", 1)
    workers = preview("larger_workers", 1)
    missing = preview("larger_workers", 2)
    require(
        "replica shortfall: 1 live, 2 expected" in missing["refusals"],
        "missing replica not reported",
    )
    identity = workers["replicas"][0]["current_identity"]
    require(
        isinstance(identity, str)
        and identity
        and all(
            item["replicas"][0]["current_identity"] == identity
            for item in (cache, missing)
        ),
        "preview changed worker identity",
    )
    require(
        cache["impact"]["extra_bytes_per_revision"] == extra
        and workers["impact"]["extra_bytes_per_revision"] == 0,
        "unexpected cache impact",
    )
    # Omit the review token, replica and job names, tenant data and free text.
    return {
        "cache_growth_per_revision": extra,
        "worker_identity_sha256": cap.sha(identity.encode()),
        "cache_refusals": len(cache["refusals"]),
        "worker_refusals": len(workers["refusals"]),
        "missing_replica_refused": True,
    }


def select(rows, size, highest):
    require(
        size in {"default", "upgrade", "highest"}
        and (size == "highest") == bool(highest),
        "size selection",
    )
    require(
        any(r["name"] == "ocr.pages" and r.get("source") == "upgrade" for r in rows)
        == (size == "upgrade"),
        "database upgrade state",
    )
    result = {}
    effective = {r["name"]: r["value"] for r in rows}
    upgraded = upgrade_defaults() if size == "upgrade" else {}
    for r in rows:
        name = r["name"]
        maximum = r["maximum"]
        selected = r["value"]
        retained = name in (
            "ocr.pages",
            "extraction.text_bytes",
            "extraction.coordinate_bytes",
        )
        if retained:
            require(
                (r.get("source") == "upgrade") == (size == "upgrade"),
                "mixed defaults: " + name,
            )
        if name in upgraded:
            require(selected == upgraded[name], "unexpected retained limit: " + name)
        elif name != highest and name == "mcp.requests" and r["default"] == 0:
            require(
                r["source"] == "ordinary_slots"
                and selected == max(1, effective["requests.ordinary"] // 2),
                "unexpected effective limit: " + name,
            )
        elif selected is not None and r["default"] is not None and name != highest:
            require(selected == r["default"], "unexpected effective limit: " + name)
        if name == highest:
            require(maximum is not None, "no finite maximum")
            selected = maximum
        result[name] = dict(
            **CASES[name],
            default=r["default"],
            maximum=maximum,
            effective=r["value"],
            selected=selected,
            above=None if maximum is None else maximum + 1,
        )
    require(not highest or highest in result, "unknown maximum")
    return result


TARGETS = {
    "neighbor_ratio": 1.5,
    "health_ms": 1000,
    "error_per_mille": 1,
    "incorrect": 0,
    "wrong_refusal": 0,
    "memory": "proposed: warmed idle RSS + request.memory_bytes + clients × request.working_bytes. Server excludes ordinary working buffers from the shared pool.",
    "proposed": "Every search must match its solo reference. A faster wrong answer is unusable. Health must always respond within one second to stay useful during admission pressure.",
}
GROUPS = ("documents", "builds", "questions", "evidence", "reports")


def profile(short, load):
    return {
        "classification": "trial",
        "other_load": load,
        "targets": TARGETS,
        "seconds": 2 if short else 120,
        "short": short,
        "groups": GROUPS,
        "seed": cap.load("smoke")["seed"],
        "scan_pages": 3 if short else 300,
        "cells": 1000 if short else 1_000_000,
        "word_bytes": 50_000 if short else 50_000_000,
        "text_pages": 10 if short else 1000,
    }


def sample(fn, epoch=0):
    start = clock()
    row = {"start_ms": (start - epoch) * 1000}
    try:
        fn()
        row["outcome"] = "completed"
    except cap.Problem as exc:
        expected = (exc.status, exc.slug) == (503, "overloaded")
        row.update(
            status=exc.status,
            outcome="refused" if expected else "failed",
            wrong_refusal=not expected,
            overloaded=expected,
        )
    except cap.Broken as exc:
        row.update(outcome="failed", incorrect=True, check=str(exc))
    except (
        OSError,
        http.client.HTTPException,
        ValueError,
        KeyError,
        TypeError,
        IndexError,
    ) as exc:
        row.update(outcome="failed", error=type(exc).__name__)
    row["ms"] = (clock() - start) * 1000
    return row


def window(large, small, neighbor, health, seconds, interval):
    tasks = [("large", f) for f in large] + [
        ("small", small),
        ("neighbor", neighbor),
        ("health", health),
    ]
    barrier = threading.Barrier(len(tasks), timeout=30)
    epoch = clock()

    def work(fn):
        barrier.wait()
        end = clock() + seconds
        rows = []
        while True:
            rows.append(sample(fn, epoch))
            if clock() + interval >= end:
                return rows
            time.sleep(interval)

    result = {k: [] for k, _ in tasks}
    with ThreadPoolExecutor(max_workers=len(tasks)) as pool:
        jobs = [(kind, pool.submit(work, fn)) for kind, fn in tasks]
        for index, (kind, job) in enumerate(jobs):
            for row in job.result():
                result[kind].append(dict(row, worker=index))
    return result


def evaluate(solo, rows):
    stats = {k: cap.summary(v) for k, v in rows.items()}
    baseline = cap.summary(solo)
    base = baseline["p95_ms"]
    p95 = stats["neighbor"]["p95_ms"]
    ratio = p95 / base if base and p95 is not None else None
    health = max((r["ms"] for r in rows["health"]), default=None)
    all_rows = [r for lane in rows.values() for r in lane]
    errors = sum(r["outcome"] == "failed" for r in all_rows)
    wrong = sum(bool(r.get("wrong_refusal")) for r in all_rows)
    incorrect = sum(bool(r.get("incorrect")) for r in all_rows)

    # Intersect actual operation intervals, not just start barriers.
    def overlaps(lane):
        def span(r):
            return (r.get("start_ms", 0), r.get("start_ms", 0) + r["ms"])

        intervals = sorted(
            span(r) for r in rows["large"] if r["outcome"] == "completed"
        )
        index = 0
        for begin, end in sorted(span(r) for r in lane if r["outcome"] == "completed"):
            while index < len(intervals) and intervals[index][1] <= begin:
                index += 1
            if index < len(intervals) and intervals[index][0] < end:
                return True
        return False

    overlap = {k: overlaps(rows[k]) for k in ("neighbor", "small", "health")}
    workers = {r.get("worker") for r in rows["large"]}
    successful = {r.get("worker") for r in rows["large"] if r["outcome"] == "completed"}
    met = (
        workers == successful
        and all(overlap.values())
        and baseline["completed"] == len(solo)
        and all(stats[k]["completed"] == len(rows[k]) for k in overlap)
        and ratio is not None
        and ratio <= TARGETS["neighbor_ratio"]
        and health is not None
        and health <= TARGETS["health_ms"]
        and errors * 1000 <= len(all_rows) * TARGETS["error_per_mille"]
        and wrong == TARGETS["wrong_refusal"]
        and incorrect == TARGETS["incorrect"]
    )
    return {
        "met": met,
        "solo": baseline,
        "summary": stats,
        "neighbor_ratio": ratio,
        "health_max_ms": health,
        "errors": errors,
        "wrong_refusal": wrong,
        "incorrect": incorrect,
        "overlap": overlap,
        "overloaded": sum(r["outcome"] == "refused" for r in all_rows),
    }


def memory(rest, peak, pool, working, clients, counters=None, peaks=None):
    bound = rest + pool + working * clients
    first = next((k for k, v in (peaks or {}).items() if v > bound), None)
    reserved = (counters or {}).get("munarium_request_memory_peak_bytes")
    # High-water marks need not coincide. Subtracting the largest reservation
    # gives a lower bound on the growth the request pool cannot explain.
    outside = max(0, peak - rest - reserved) if reserved is not None else None
    suspects = {
        "setup": "setup, extraction or retained index pages",
        "documents": "document handling outside the request pool",
        "builds": "build preparation or retained index pages",
        "questions": "retrieval or completion buffers",
        "evidence": "evidence decoding or page serialization",
        "reports": "audit reads or page serialization",
    }
    owner = suspects.get(first, "unattributed Server allocations")
    if reserved is not None and reserved > pool:
        owner = "request pool reservations above the configured limit"
    return {
        "server_counters": counters,
        "outside_pool_lower_bound": outside,
        "first_window_over_bound": first,
        "likely_owner": owner if peak > bound else None,
        "rest": rest,
        "peak": peak,
        "pool": pool,
        "working": working,
        "clients": clients,
        "bound": bound,
        "excess": max(0, peak - bound),
        "met": peak <= bound,
    }


def rss(pid):
    """Current and lifetime high-water resident bytes of the owned Server."""
    if platform.system() == "Windows":
        import ctypes as c
        from ctypes import wintypes as w

        class Counters(c.Structure):
            _fields_ = [
                ("cb", w.DWORD),
                ("faults", w.DWORD),
                ("peak", c.c_size_t),
                ("current", c.c_size_t),
                ("other", c.c_size_t * 6),
            ]

        stats = Counters()
        stats.cb = c.sizeof(stats)
        kernel = c.WinDLL("kernel32", use_last_error=True)
        kernel.OpenProcess.restype = w.HANDLE
        handle = kernel.OpenProcess(0x410, False, pid)
        if not handle:
            raise c.WinError(c.get_last_error())
        try:
            if not c.WinDLL("psapi", use_last_error=True).GetProcessMemoryInfo(
                w.HANDLE(handle), c.byref(stats), stats.cb
            ):
                raise c.WinError(c.get_last_error())
            return stats.current, stats.peak
        finally:
            kernel.CloseHandle(w.HANDLE(handle))
    fields = Path(f"/proc/{pid}/status").read_text().splitlines()
    values = {
        line.split(":")[0]: int(line.split()[1]) * 1024
        for line in fields
        if line.startswith(("VmRSS:", "VmHWM:"))
    }
    return values["VmRSS"], values["VmHWM"]


def host_cpu():
    """Host-wide cumulative total and idle ticks, without process identities."""
    if platform.system() == "Windows":
        import ctypes as c

        idle, kernel, user = c.c_uint64(), c.c_uint64(), c.c_uint64()
        if not c.WinDLL("kernel32", use_last_error=True).GetSystemTimes(
            c.byref(idle), c.byref(kernel), c.byref(user)
        ):
            raise c.WinError(c.get_last_error())
        return kernel.value + user.value, idle.value
    with Path("/proc/stat").open() as src:
        ticks = list(map(int, src.readline().split()[1:9]))
    return sum(ticks), ticks[3] + ticks[4]


def host_busy(before, after):
    total = after[0] - before[0]
    idle = after[1] - before[1]
    if total <= 0 or not 0 <= idle <= total:
        return None
    return round(100 * (total - idle) / total, 2)


def record(args, runner):
    p = profile(not args.full, args.other_load)
    data = {
        "schema": 1,
        "procedure": "Server limits",
        "profile": p,
        "size": args.size,
        "highest": args.highest,
        "capacity_statement": cap.STATEMENT,
        "capacity_number": None,
        "open": OPEN.copy(),
        "computer": {
            "os": platform.platform(),
            "cpus": args.cpus,
            "memory_mib": args.memory_mib,
            "postgres": args.postgres,
        },
        "started_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "state": "running",
        "phases": {},
        "stage": "startup",
    }
    start = clock()
    with args.output.open("xb") as out:
        out.write(cap.canonical(data))
        out.flush()
        try:
            first = host_cpu()
            time.sleep(0.25)
            data["computer"]["busy_percent_before_server"] = host_busy(
                first, host_cpu()
            )
            runner(args, data)
            require(
                set(data["phases"]) == set(GROUPS) and data.get("recovered"),
                "missing phase",
            )
            require(
                data.get("server_version") and data.get("limits"),
                "missing Server identity",
            )
            data["targets_met"] = data["memory"]["met"] and all(
                v["met"] for v in data["phases"].values()
            )
            data["state"] = "complete" if data["targets_met"] else "missed"
        except KeyboardInterrupt:
            data["state"] = "interrupted"
        except cap.Problem as exc:
            data.update(state="failed", failure="HTTP", status=exc.status)
        except cap.Broken as exc:
            data.update(state="failed", failure=str(exc))
        except (
            OSError,
            http.client.HTTPException,
            ValueError,
            KeyError,
            TypeError,
            IndexError,
            RuntimeError,
        ) as exc:
            data.update(state="failed", failure=type(exc).__name__)
        if data["state"] in ("failed", "interrupted"):
            p["classification"] = "trial"
        data["elapsed_seconds"] = clock() - start
        data["id"] = cap.sha(cap.canonical(data))
        out.seek(0)
        out.write(cap.canonical(data) + b"\n")
        out.truncate()
    return {"complete": 0, "missed": 2, "interrupted": 3}.get(data["state"], 1)


def recover(read, send):
    def absent():
        try:
            read()
        except cap.Problem as exc:
            require(
                (exc.status, exc.slug) == (404, "not-found"),
                "unexpected source refusal",
            )
            return
        raise cap.Broken("partial source readable")

    absent()
    send(True)
    absent()
    send(False)
    require(read() is True, "source retry differs")


def documents(seed, short):
    """Minimal OOXML packages and PDF 1.4 with deterministic bytes."""
    import io
    import zipfile
    import zlib

    p = profile(short, "shared")
    ns = "http://schemas.openxmlformats.org"
    rel = ns + "/officeDocument/2006/relationships"

    def package(main, kind, body, extra):
        buf = io.BytesIO()
        parts = {
            "[Content_Types].xml": f'<Types xmlns="{ns}/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/{main}" ContentType="application/vnd.openxmlformats-officedocument.{kind}.main+xml"/>{extra}</Types>',
            "_rels/.rels": f'<Relationships xmlns="{ns}/package/2006/relationships"><Relationship Id="rId1" Type="{rel}/officeDocument" Target="{main}"/></Relationships>',
            **body,
        }
        with zipfile.ZipFile(buf, "w") as archive:
            for name, text in parts.items():
                archive.writestr(
                    zipfile.ZipInfo(name), text, compress_type=zipfile.ZIP_DEFLATED
                )
        return buf.getvalue()

    def sheet():
        yield f'<worksheet xmlns="{ns}/spreadsheetml/2006/main"><sheetData>'
        for i in range(1, 1 + p["cells"] // 10):
            yield f'<row r="{i}">'
            for j in range(10):
                yield f'<c r="{chr(65 + j)}{i}"><v>{(i * seed + j) % 100000}</v></c>'
            yield "</row>"
        yield "</sheetData></worksheet>"

    workbook = package(
        "xl/workbook.xml",
        "spreadsheetml.sheet",
        {
            "xl/workbook.xml": f'<workbook xmlns="{ns}/spreadsheetml/2006/main" xmlns:r="{rel}"><sheets><sheet name="Cedar" sheetId="1" r:id="rId1"/></sheets></workbook>',
            "xl/_rels/workbook.xml.rels": f'<Relationships xmlns="{ns}/package/2006/relationships"><Relationship Id="rId1" Type="{rel}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>',
            "xl/worksheets/sheet1.xml": "".join(sheet()),
        },
        '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>',
    )
    line = f"Cedar orchard {seed} annual harvest. "
    paragraph = (line * 100)[:2000]
    word = package(
        "word/document.xml",
        "wordprocessingml.document",
        {
            "word/document.xml": f'<w:document xmlns:w="{ns}/wordprocessingml/2006/main"><w:body>'
            + f"<w:p><w:r><w:t>{paragraph}</w:t></w:r></w:p>"
            * (p["word_bytes"] // len(paragraph))
            + "</w:body></w:document>"
        },
        "",
    )

    def pdf(count, scan):
        def stream(data, attributes=""):
            return (
                f"<< {attributes} /Length {len(data)} >>\nstream\n".encode()
                + data
                + b"\nendstream"
            )

        kids = " ".join(f"{4 + (3 if scan else 2) * i} 0 R" for i in range(count))
        objects = [
            b"<< /Type /Catalog /Pages 2 0 R >>",
            f"<< /Type /Pages /Count {count} /Kids [{kids}] >>".encode(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        ]
        for i in range(count):
            if scan:
                # Monochrome raster of the synthetic report's bars and ruled rows.
                pixels = bytearray(b"\xff" * (80 * 880))
                for y in range(40, 840, 20):
                    width = 10 + (seed + i + y) % 56
                    for j in range(8):
                        off = (y + j) * 80 + 6
                        pixels[off : off + width] = bytes(width)
                image = zlib.compress(pixels)
                content = b"q 550 0 0 750 30 20 cm /PageImage Do Q"
                resources = f"<< /XObject << /PageImage {len(objects) + 3} 0 R >> >>"
            else:
                content = (
                    "BT /F1 11 Tf 35 750 Td 15 TL "
                    + " ".join(
                        f"({line} Page {i + 1} row {j}) Tj T*" for j in range(45)
                    )
                    + " ET"
                ).encode()
                resources = "<< /Font << /F1 3 0 R >> >>"
            objects.extend(
                [
                    f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources {resources} /Contents {len(objects) + 2} 0 R >>".encode(),
                    stream(content),
                ]
            )
            if scan:
                objects.append(
                    stream(
                        image,
                        "/Type /XObject /Subtype /Image /Width 640 /Height 880 /BitsPerComponent 1 /ColorSpace /DeviceGray /Filter /FlateDecode",
                    )
                )
        raw = bytearray(b"%PDF-1.4\n")
        offsets = []
        for n, obj in enumerate(objects, 1):
            offsets.append(len(raw))
            raw.extend(f"{n} 0 obj\n".encode() + obj + b"\nendobj\n")
        xref = len(raw)
        raw.extend(f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode())
        for off in offsets:
            raw.extend(f"{off:010d} 00000 n \n".encode())
        raw.extend(
            f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
        )
        return bytes(raw)

    return {
        "ledger.xlsx": workbook,
        "brief.docx": word,
        "text.pdf": pdf(p["text_pages"], False),
        "scan.pdf": pdf(p["scan_pages"], True),
    }


ENV = {
    "build.parallel_sources": "MUNARIUM_DATASTORE_DIRECT_SPOOL_SOURCES",
    "build.preparation_bytes": "MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES",
    "pdf.workers": "MUNARIUM_PDF_EXTRACTION_CONCURRENCY",
    "answer.sources": "MUNARIUM_ANSWER_MAX_SOURCES",
    "answer.source_bytes": "MUNARIUM_ANSWER_MAX_SOURCE_BYTES",
    "answer.citations": "MUNARIUM_ANSWER_MAX_CITATIONS",
    "answer.bytes": "MUNARIUM_ANSWER_MAX_BYTES",
    "mcp.requests": "MUNARIUM_MCP_MAX_CONCURRENCY",
    "mcp.output_bytes": "MUNARIUM_MCP_RESULT_MAX_BYTES",
    "mcp.whole_table_reads_timeout_secs": "MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS",
    "inference.calls": "MUNARIUM_INFERENCE_CONCURRENCY",
    "curation.record_bytes": "MUNARIUM_CURATION_MAX_RECORD_BYTES",
    "curation.text_bytes": "MUNARIUM_CURATION_MAX_TEXT_BYTES",
    "certified.records": "MUNARIUM_CERTIFIED_MAX_RECORDS",
    **{
        name: "MUNARIUM_MAX_TOKENS_" + name.split(".")[1].upper()
        for name in CASES
        if name.startswith("tokens.") and name != "tokens.complete_request"
    },
}
HIGHEST = (
    *ENV,
    "session.top_k",
    "session.candidate_n",
    "session.context_chars",
    "evidence.rows",
    "report.rows",
)


# The five load windows do not use these independent request and policy paths.
# Their default, maximum and above-maximum cases remain in the boundary plan.
PLAN_ONLY = {
    name: reason
    for names, reason in (
        (
            "quota.ingested_bytes_per_day quota.stored_bytes quota.requests_per_minute",
            "storage width, not a load volume",
        ),
        (
            "document.bytes",
            "load documents are small, and the PostgreSQL store takes at most 256 MiB",
        ),
        (
            "vocabulary.generated_groups vocabulary.sample_documents vocabulary.document_chars",
            "no vocabulary generation",
        ),
        (
            "session.probe_candidates session.candidate_pool session.parallel_collections",
            "fixed two-collection comparison without a selection policy",
        ),
        ("session.layer_deadline_ms", "no Matrix evidence layers"),
        (
            "query.passages query.context_chars query.candidates query.parallel_indexes",
            "session turns do not use collection query policies",
        ),
        (
            "inference.rerank_candidates inference.rerank_document_bytes",
            "local stand-in handles completion only",
        ),
        (
            "search.top_k session.verification_retries token.ttl_seconds",
            "session turns use neither plain search nor corrections, and token lifetime is not load",
        ),
        (
            (
                "code_mode.table_rows code_mode.table_bytes code_mode.queue_length "
                "code_mode.queue_tenant code_mode.token_runs code_mode.wait_ms code_mode.connections"
            ),
            "load run has no compute worker",
        ),
        (
            "evidence.accesses mcp.list mcp.turns mcp.evidence_rows console.list console.audit_rows report.console_rows report.list report.endpoints review.page evaluation.page",
            "page load uses evidence rows and audit reports",
        ),
    )
    for name in names.split()
}


def settings(args, root):
    return {
        "MUNARIUM_DATASTORE_BUILDER": "enabled",
        "MUNARIUM_DATASTORE_BUILDER_POLL_MS": "250",
        "MUNARIUM_DATASTORE_DIRECT_SPOOL": "enabled",
        "MUNARIUM_DATASTORE_LOCAL_ROOT": str(Path(root) / "local"),
        "MUNARIUM_DATASTORE_ARTIFACT_STORE": "file",
        "MUNARIUM_PDF_EXTRACTION": "isolated",
        "MUNARIUM_INDEX_RECIPE": "reuse@1",
    }


def upload(client, tenant, owner, filename, body, partial=False):
    token, uid, _ = tenant.rw
    digest = cap.sha(body)
    source = "src-" + cap.sha(f"{owner}/{filename}".encode())[:16]
    media = {
        "pdf": "application/pdf",
        "xlsx": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "docx": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "txt": "text/plain",
    }
    headers = {
        "Authorization": "Bearer " + token,
        "X-Munarium-Uid": uid,
        "X-Filename": filename,
        "X-Content-Sha256": digest,
        "Content-Type": media[filename.split(".")[-1]],
        "Content-Length": str(len(body)),
    }
    import json
    import socket

    with contextlib.closing(cap.connect(client.origin, 60)) as conn:
        conn.request(
            "PUT", "/v1/sources", body[: len(body) // 2] if partial else body, headers
        )
        if partial:
            conn.sock.shutdown(socket.SHUT_WR)
            # Wait for the server to observe EOF before checking the source.
            try:
                reply = conn.getresponse()
                reply.read()
                require(reply.status >= 400, "accepted interrupted source")
            except (http.client.RemoteDisconnected, ConnectionResetError):
                pass
            return
        reply = conn.getresponse()
        result = json.loads(reply.read())
        if reply.status != 200:
            raise cap.Problem(
                reply.status,
                cap.problem_slug(
                    reply.status, result, reply.headers.get_content_type()
                ),
            )
        require(
            result["source_id"] == source
            and result["content_hash"] == digest
            and result["bytes_len"] == len(body),
            "uploaded source differs",
        )


def document_worker(client, tenant, owner, name, body):
    # Revisiting a path would measure the already-stored source on every retry.
    ordinal = 0

    def store():
        nonlocal ordinal
        ordinal += 1
        upload(client, tenant, owner, f"load/{ordinal}/{name}", body)

    return store


def bulk_manifest(tenant, limit):
    """Separate the declared session bound from the files actually transferred."""
    import base64

    name = "upload.bulk_session_documents"
    root = "/v1/ingest/bulk"

    def post(path, body):
        return tenant.call(tenant.rw, root + path, body)

    def declare(total):
        return post("/manifest", {"total": total})

    at_limit = declare(limit)
    try:
        require(
            at_limit["status"] == "collecting"
            and at_limit["total"] == limit
            and at_limit["received"] == 0,
            "manifest at limit",
        )
    finally:
        post("/" + at_limit["bulk_id"] + "/cancel", {})
    try:
        unexpected = declare(limit + 1)
    except cap.Problem as exc:
        named_refusal(name, exc.status, exc.slug, exc.detail)
    else:
        post("/" + unexpected["bulk_id"] + "/cancel", {})
        raise cap.Broken("accepted oversized manifest")

    prefix = "/" + declare(2)["bulk_id"]
    files = []
    for part in (1, 2):
        path = f"manifest/part-{part}.txt"
        content = f"part {part} of two\n".encode()
        entry = {"filename": path, "media_type": "text/plain"}
        files.append(dict(entry, content_base64=base64.b64encode(content).decode()))
        payload = {
            "part": part,
            "files": [dict(entry, sha256=cap.sha(content), bytes_len=len(content))],
        }
        progress = post(prefix + "/parts", payload)
        require(progress["received"] == part, "bulk part count")
        if part == 1:
            require(post(prefix + "/parts", payload) == progress, "bulk part replay")
    require(post(prefix + "/seal", {})["status"] == "open", "manifest seal")
    needed = tenant.call(tenant.rw, root + prefix + "/needed?limit=2")
    require(
        needed["needed"] == [f["filename"] for f in files]
        and needed.get("next_after") is None,
        "manifest needed files",
    )
    progress = post(prefix + "/chunk", {"files": files})
    require(progress["failed"] == 0 and progress["pending"] == 0, "bulk chunk")
    done = post(prefix + "/complete", {})
    require(done["status"] == "completed" and done["stored"] == 2, "bulk completion")
    return {
        "accepted_total": limit,
        "refused_total": limit + 1,
        "parts": 2,
        "replayed": 1,
        "stored": done["stored"],
    }


def recovery(client, tenant, owner, p):
    path = "recovery/cedar.txt"
    body = f"Orchard {p['seed']}\n".encode() * (300_000 if p["short"] else 5_000_000)
    source = "src-" + cap.sha(f"{owner}/{path}".encode())[:16]

    def read():
        row = tenant.call(tenant.rw, "/v1/sources/" + source)
        return (
            row["source_id"] == source
            and row["filename"] == path
            and row["content_hash"] == cap.sha(body)
            and row["bytes_len"] == len(body)
        )

    recover(read, lambda partial: upload(client, tenant, owner, path, body, partial))
    return {
        "bytes": len(body),
        "sha256": cap.sha(body),
        "absent_after_eof": True,
        "verified_retry": True,
    }


def evidence_table(owner, n, seed):
    csv = (
        "region,amount\n" + "".join(f"Orchard{seed}-{i},10.00\n" for i in range(n + 1))
    ).encode()
    digest = "sha256:" + cap.sha(csv)
    manifest = {
        "contract_version": "0.1.0",
        "canon": "canon@1",
        "tenant": owner,
        "kind": "table",
        "logical_result_hash": digest,
        "artifact_hash": digest,
        "bytes_len": len(csv),
        "media_type": "text/csv; charset=utf-8",
        "source": {"source_id": "fiction", "source_version": 1, "adapter": "postgres"},
        "versions": {"policy": "capacity@1"},
        "schema": {
            "columns": [
                {
                    "id": "c1",
                    "name": "region",
                    "type": "string",
                    "nullable": False,
                    "key": True,
                },
                {
                    "id": "c2",
                    "name": "amount",
                    "type": "decimal",
                    "nullable": False,
                    "scale": 2,
                },
            ]
        },
        "identity": {"row_id_rule": "keys", "rows": n + 1},
        "completeness": {"truncated": False},
        "snapshot_vector": [{"source_id": "fiction", "replay_level": "sealed_result"}],
        "execution": {
            "started_at": "2026-11-20T10:00:00Z",
            "ended_at": "2026-11-20T10:00:01Z",
        },
        "authorization_class": {"access_level": 0, "compartments": []},
    }
    return manifest, csv


def grant_put(origin, actor, path, csv, mode, limits):
    """Keep the same declared length across interruption and retry."""
    import json
    import select
    import socket

    token, uid, _ = actor
    headers = {
        "Authorization": "Bearer " + token,
        "X-Munarium-Uid": uid,
        "Content-Type": "application/octet-stream",
        "Content-Length": str(len(csv)),
    }
    timeout = limits[mode] + 15 if mode in limits else 60
    with contextlib.closing(cap.connect(origin, timeout)) as conn:
        start = clock()
        conn.request("PUT", path, csv if mode == "retry" else csv[:1], headers)
        if mode == "interrupt":
            conn.sock.shutdown(socket.SHUT_WR)
            try:
                reply = conn.getresponse()
                reply.read()
                require(400 <= reply.status < 500, "interrupted evidence PUT")
            except (http.client.RemoteDisconnected, ConnectionResetError):
                pass
            return
        if mode == "evidence.upload_seconds":
            # Stay under the idle limit without finishing the body. Stop
            # sending as soon as the server answers, even on early failure.
            interval = limits["evidence.upload_idle_seconds"] / 2
            sent = 1
            while True:
                left = limits[mode] - (clock() - start)
                if (
                    left <= 0
                    or select.select([conn.sock], [], [], min(interval, left))[0]
                ):
                    break
                if clock() - start >= limits[mode]:
                    break
                require(sent + 1 < len(csv), "deadline fixture exhausted")
                conn.send(csv[sent : sent + 1])
                sent += 1
        remaining = timeout - (clock() - start)
        require(remaining > 0, "evidence upload exceeded deadline")
        conn.sock.settimeout(remaining)
        reply = conn.getresponse()
        elapsed = clock() - start
        raw = reply.read()
        if mode == "retry":
            require(reply.status == 204, "evidence retry")
            return
        problem = json.loads(raw)
        slug = cap.problem_slug(reply.status, problem, reply.headers.get_content_type())
        named_refusal(mode, reply.status, slug, problem.get("detail", ""))
        require(limits[mode] <= elapsed <= timeout, "evidence deadline timing")
        return elapsed


def evidence_recovery(origin, tenant, owner, profile, limits):
    from urllib.parse import urlencode

    manifest, csv = evidence_table(owner, 1000, profile["seed"] + 1)
    sealed = tenant.call(tenant.rw, "/v1/evidence", {"manifest": manifest})
    require(sealed["state"] == "pending" and sealed["created"], "fresh grant")
    root = "/v1/evidence/" + sealed["evidence_id"]
    path = root + "/bytes?" + urlencode({"grant": sealed["grant"]["grant_id"]})
    observed = {}
    modes = ["interrupt"]
    if not profile["short"]:
        modes.extend(("evidence.upload_idle_seconds", "evidence.upload_seconds"))
    for mode in modes:
        elapsed = grant_put(origin, tenant.rw, path, csv, mode, limits)
        cap.refused(
            lambda: tenant.call(tenant.rw, root + "/commit", {}),
            409,
            "evidence-not-committed",
            "partial evidence committed",
        )
        cap.refused(
            lambda: tenant.call(tenant.rw, root),
            409,
            "evidence-not-committed",
            "partial evidence readable",
        )
        if mode != "interrupt":
            observed[mode] = elapsed
    grant_put(origin, tenant.rw, path, csv, "retry", limits)
    saved = tenant.call(tenant.rw, root + "/commit", {})
    require(
        saved["committed"]
        and saved["state"] == "committed"
        and saved["evidence_id"] == sealed["evidence_id"],
        "evidence commit after retry",
    )
    read = tenant.call(tenant.rw, root)
    require(
        read["evidence_id"] == sealed["evidence_id"]
        and read["artifact_hash"] == manifest["artifact_hash"]
        and read["bytes_len"] == len(csv),
        "retried evidence identity, digest or length differs",
    )
    return {"bytes": len(csv), "verified_retry": True, "deadlines_seconds": observed}


def evidence(tenant, owner, n, seed):
    import base64

    manifest, csv = evidence_table(owner, n, seed)
    sealed = tenant.call(
        tenant.rw,
        "/v1/evidence",
        {"manifest": manifest, "bytes_base64": base64.b64encode(csv).decode()},
    )
    path = "/v1/evidence/" + sealed["evidence_id"] + f"/rows?limit={n}"

    def page():
        reply = tenant.call(tenant.rw, path)
        require(
            reply["total"] == n + 1
            and reply["has_more"]
            and len(reply["rows"]) == n
            and all(
                row == {"region": f"Orchard{seed}-{i}", "amount": "10.00"}
                for i, row in enumerate(reply["rows"])
            ),
            "evidence page",
        )

    return page


def prepare_build(tenant, mix):
    import base64

    name = tenant.cols[0] + "build"
    col = tenant.call(
        tenant.rw, "/v1/collections", {"name": name, "shape_ref": tenant.cols[0] + "@1"}
    )

    def ingest(filename, body):
        media = {
            "txt": "text/plain",
            "pdf": "application/pdf",
            "xlsx": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "docx": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        }
        result = tenant.call(
            tenant.rw,
            "/v1/ingest",
            {
                "filename": "build/" + filename,
                "media_type": media[filename.split(".")[-1]],
                "collections": [name],
                "content_base64": base64.b64encode(body).decode(),
                "sha256": cap.sha(body),
            },
        )
        require(
            result.get("bound_to") == [name] and result["sha256"] == cap.sha(body),
            "build input",
        )

    for filename, body in mix.items():
        ingest(filename, body)

    ordinal = 0

    def build():
        nonlocal ordinal
        ordinal += 1
        # Change the input set so a converged job cannot stand in for a build.
        ingest(
            f"edition-{ordinal}.txt", f"Cedar {tenant.seed} edition {ordinal}".encode()
        )
        path = "/v1/index-build-jobs"
        job = tenant.call(
            tenant.rw,
            path,
            {"kind": "direct", "collection_id": col["id"], "max_chars": 4096},
        )
        end = clock() + 300
        while job["state"] in ("pending", "running"):
            require(clock() < end, "build deadline")
            time.sleep(0.1)
            job = tenant.call(tenant.rw, path + "/" + job["job_id"])
        require(
            job["state"] == "succeeded"
            and job["result"]["index_version_id"]
            and job["result"]["committed"],
            "direct build",
        )

    return build


def boundary(data, name, fn):
    try:
        fn()
    except cap.Problem as exc:
        entry = {
            "status": exc.status,
            "slug": exc.slug
            if exc.slug in {v["slug"] for v in CASES.values()}
            else "unknown",
            "named": name in exc.detail,
            "matched": False,
        }
        data["boundaries"][name] = entry
        named_refusal(name, exc.status, exc.slug, exc.detail)
        bound = data["cases"][name]["selected"]
        if name == "session.comparison_bytes":
            require(
                exc.detail
                == f"provider error: {name} limit {bound} bytes, received {bound + 1} (fixed in Server)",
                "comparison byte refusal detail",
            )
        entry.update(matched=True, accepted_bytes=bound, refused_bytes=bound + 1)
        return
    raise cap.Broken("missing refusal: " + name)


def prepare_turn(tenant, fixture, values, data):
    import base64

    name = tenant.cols[0] + "turn"
    busy = cap.Tenant(
        tenant.call, tenant.rw, tenant.manager, [name, name + "other"], [], tenant.seed
    )
    chars = values["session.context_chars"]
    top = values["session.top_k"]
    busy.configure(
        f"http://127.0.0.1:{fixture.server_port}",
        completion={
            "maxTokens": values["tokens.turn_completion"],
            "contextCharBudget": chars,
            "multiCollection": True,
            "promptTemplate": "Evidence: {context}\nQuestion: {query}",
        },
        retrieval={
            "topK": top,
            "candidateN": values["session.candidate_n"],
            "rrfK": 60,
        },
        chunk_chars=41000 if chars > 100000 else 4096,
    )
    for col in busy.cols:
        for n in range(max(6, top // 2)):
            phrase = f"Parcel {tenant.seed} cedar orchard route {n}. "
            text = (phrase * (max(140, chars // top // len(phrase) + 5)))[
                : max(1024, int(chars / top * 0.85))
            ].encode()
            reply = busy.call(
                busy.rw,
                "/v1/ingest",
                {
                    "filename": f"{col}/{n}.txt",
                    "media_type": "text/plain",
                    "content_base64": base64.b64encode(text).decode(),
                    "sha256": cap.sha(text),
                },
            )
            require(reply.get("bound_to") == [col], "context input")
            busy.counts[col] += 1
    busy.build([])
    question = ("cedar orchard " * (values["question.bytes"] // 14 + 1))[
        : values["question.bytes"] - 1
    ] + "x"

    def turn(expected=None):
        before = len(fixture.times)
        session = busy.call(busy.rw, f"/v1/runbooks/{name}@1/sessions", {})
        path = "/v1/sessions/" + session["session_id"]
        try:
            result = busy.call(
                busy.rw, path + "/turns", {"query": question, "complete": True}
            )
            require(
                result["completion"]["text"] == (expected or fixture.answer)
                and len(fixture.times) == before + 1
                and result["hits"]
                and set(result["collections_searched"]) == set(busy.cols),
                "stand-in completion",
            )
        finally:
            busy.call(busy.rw, path + "/close", {})

    # Use a real two-collection turn so the comparison reply check runs.
    answer = fixture.answer
    try:
        length = values["session.comparison_bytes"]
        envelope = '{"answer":"","conflicts":[]}'
        narrative = "C" * (length - len(envelope))
        fixture.answer = envelope.replace('""', f'"{narrative}"')
        require(len(fixture.answer.encode()) == length, "comparison fixture size")
        turn(narrative)
        fixture.answer = envelope.replace('""', f'"{narrative}x"')
        before = len(fixture.times)
        boundary(data, "session.comparison_bytes", turn)
        require(len(fixture.times) == before + 1, "comparison fixture unused")
    finally:
        fixture.answer = answer
    return turn


def stop_probe(server, client, manager):
    # Terminating the child before its audit queue has drained would lose the
    # probe's own limits request. Check it on the process that handled it.
    client.drain(manager)
    server.close()
    client.close()


def after_probe(fetch, timeout=65):
    # The stopped sizing probe remains a second replica until its heartbeat
    # expires. Preserve the fleet check and require ordinary defaults afterward.
    end = clock() + timeout
    while True:
        rows = fetch()
        if not any(r["source"] == "replica_fleet" for r in rows):
            return rows
        require(clock() < end, "probe heartbeat still counted")
        time.sleep(1)


def run(args, data, server, pairs):
    p = data["profile"]
    compiled = snapshot()
    origin = cap.target(args.target, None)
    ops = cap.target(args.ops, None)
    require(origin.port != 11434 and ops.port != 11434, "reserved port")
    data.update(
        server_sha256=server.digest,
        compiled=compiled,
        boundaries={},
        limitations=[
            "no OCR",
            "no paid extraction",
            "no proof of workbook extraction outside 64-bit Linux",
            "process RSS excludes child processes",
            "case table is a plan, only observed checks ran",
        ],
    )
    with (
        contextlib.closing(cap.Client(origin, pairs)) as client,
        cap.stand_in() as fixture,
    ):
        require(fixture.server_port != 11434, "reserved port")
        fixture.answer = "Cedar " + str(p["seed"])
        actor = (pairs[0]["rw"], "orchard", 0)

        def fetch():
            return client.call(actor, "/v1/limits")["limits"]

        for attempt in range(2):
            pid = server.start(origin)
            data["stage"] = "limits"
            data["server_version"] = client.call(actor, "/version")["version"]
            start = clock()
            rows = after_probe(fetch) if attempt else fetch()
            if attempt:
                data["probe_settle_ms"] = (clock() - start) * 1000
            check_names([r["name"] for r in rows])
            data["limits"] = rows
            plan = select(rows, args.size, args.highest)
            if args.highest not in ENV or attempt:
                break
            stop_probe(server, client, (pairs[0]["mgmt"], "orchard-manager", 0))
            server.env[ENV[args.highest]] = str(plan[args.highest]["selected"])
        if args.highest in ENV:
            row = plan[args.highest]
            require(row["selected"] == row["effective"], "highest setting inactive")
        for key in (
            "extraction.text_bytes",
            "extraction.coordinate_bytes",
            "ocr.pages",
        ):
            item = next(r for r in rows if r["name"] == key)
            require(
                (item["source"] == "upgrade") == (args.size == "upgrade"),
                "mixed defaults",
            )
        for key, case in plan.items():
            case["highest_exclusion"] = PLAN_ONLY.get(key)
            case["version_maximum"] = compiled[key]["maximum"]
            case["version_default"] = compiled[key]["default"]
            case["version_above"] = (
                None if case["version_maximum"] is None else case["version_maximum"] + 1
            )
        data["cases"] = plan
        values = {k: v["selected"] for k, v in plan.items()}
        if args.size == "upgrade":
            data["stage"] = "adoption preview"
            data["adoption_preview"] = adoption_preview(server, compiled)
            # Compare the effective values again after the read-only previews.
            after = select(fetch(), "upgrade", None)
            require(
                all(after[k]["effective"] == values[k] for k in upgrade_defaults()),
                "preview changed retained limits",
            )
        data["stage"] = "small collections"
        busy, neighbor = cap.setup(cap.load("smoke"), pairs, client, fixture, data)
        owner = args.tenant_prefix + "0"

        def search(tenant):
            def execute():
                return tenant.search(tenant.readers[0], tenant.cols[0])

            expected = execute()
            return lambda: require(execute() == expected, "search mismatch")

        small, quiet = search(busy), search(neighbor)

        def health():
            with contextlib.closing(cap.connect(ops, 1)) as conn:
                conn.request("GET", "/healthz")
                reply = conn.getresponse()
                require(reply.status == 200 and reply.read() == b"ok", "health")

        health()
        rest = rss(pid)[0]
        data["stage"] = "question boundary"

        def query(n):
            return busy.call(
                busy.rw,
                cap.SEARCH,
                {
                    "collection": busy.cols[0],
                    "query": "cedar " + "x" * (n - 6),
                    "top_k": 4,
                },
            )

        require(query(values["question.bytes"])["hits"], "question at limit")
        boundary(data, "question.bytes", lambda: query(plan["question.bytes"]["above"]))
        data["stage"] = "bulk manifest"
        data["bulk_manifest"] = bulk_manifest(
            busy, values["upload.bulk_session_documents"]
        )
        data["open"] = {
            key: reason for key, reason in data["open"].items() if key != "0127"
        }
        data["stage"] = "interrupted upload"
        data["recovered"] = recovery(client, busy, owner, p)
        data["stage"] = "evidence upload"
        data["evidence_recovery"] = evidence_recovery(origin, busy, owner, p, values)
        if not p["short"]:
            data["open"].pop("114")
        data["stage"] = "generate documents"
        mix = documents(p["seed"], p["short"])
        data["documents"] = {
            name: {"bytes": len(body), "sha256": cap.sha(body)}
            for name, body in mix.items()
        }
        data["stage"] = "build inputs"
        build = prepare_build(busy, mix)
        data["stage"] = "long context"
        turn = prepare_turn(busy, fixture, values, data)
        data["stage"] = "seal"
        page = evidence(busy, owner, values["evidence.rows"], p["seed"])
        count = values["report.rows"]

        def report():
            entries = busy.call(busy.manager, f"/v1/reports/audit?limit={count}")[
                "entries"
            ]
            require(
                len(entries) == count and all(r["request_id"] for r in entries),
                "audit page",
            )

        data["stage"] = "populate audit"
        for _ in range(count):
            busy.call(busy.rw, "/v1/collections")
        client.drain(busy.manager)
        report()
        data["stage"] = "solo"
        interval = 0.04 if p["short"] else 0.2
        solo = []
        for _ in range(30 if p["short"] else 100):
            solo.append(sample(quiet))
            time.sleep(interval)
        data["solo"] = solo
        workers = [document_worker(client, busy, owner, n, b) for n, b in mix.items()]
        jobs = {
            "documents": workers,
            "builds": [build],
            "questions": [turn],
            "evidence": [page, page],
            "reports": [report, report],
        }
        peaks = {"setup": rss(pid)[1]}
        data["setup_peak_rss"] = peaks["setup"]
        clients = max(map(len, jobs.values())) + 3
        for name, large in jobs.items():
            data["stage"] = name
            cpu = host_cpu()
            raw = window(large, small, quiet, health, p["seconds"], interval)
            result = evaluate(solo, raw)
            result.update(
                raw=raw,
                peak_rss=rss(pid)[1],
                host_busy_percent=host_busy(cpu, host_cpu()),
            )
            data["phases"][name] = result
            peaks[name] = result["peak_rss"]
        data["prompt_characters"] = fixture.prompt_sizes
        counters = {
            line.split()[0]: int(float(line.split()[1]))
            for line in cap.metric_lines(ops)
            if line.split(" ")[0]
            in {
                "munarium_request_memory_peak_bytes",
                "munarium_request_memory_refusals_total",
            }
        }
        data["memory"] = memory(
            rest,
            rss(pid)[1],
            values["request.memory_bytes"],
            values["request.working_bytes"],
            clients,
            counters,
            peaks,
        )
        data["stage"] = "finished"
