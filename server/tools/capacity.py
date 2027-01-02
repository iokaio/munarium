# SPDX-License-Identifier: Apache-2.0
"""Measure a named capacity workload on a disposable Munarium deployment."""

import argparse
import base64
import bisect
import calendar
import contextlib
import functools
import hashlib
import heapq
import http.client
import io
import ipaddress
import itertools
import json
import math
import multiprocessing
import multiprocessing.connection
import os
import platform
import queue
import random
import re
import secrets
import tempfile
import threading
import time
import zipfile
from collections import Counter, deque
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from time import monotonic as clock
from urllib.parse import urlencode, urlsplit

FILE = Path(__file__).with_name("capacity.json")
TOOL = Path(__file__)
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
# The scale levels. Their names differ from the cases above so that a receipt
# of an older, much smaller case is never read as proof of a level.
LEVELS = ("level-small", "level-medium", "level-large", "level-xl")
LEVEL_SIZES = (
    "tenants",
    "users",
    "collections",
    "documents",
    "chunks",
    "lineages",
    "facts",
    "largest_lineage",
    "largest_collection",
)
# What a document and a turn of a level are: the size of a document in
# thousands of bytes, and the collections that one turn searches.
LEVEL_SHAPE = ("document_kb", "turn_collections")
# The collections of a level that have learned vectors: how many, and whether
# the largest collection is one of them.
LEVEL_VECTORS = ("vector_collections", "vectors_in_largest")
# One kind for each row of a level's mix, in thousandths of a request a second.
KINDS = (
    "turn_answer",
    "turn_retrieval",
    "session",
    "original",
    "search",
    "fact_read",
    "append",
    "code_mode",
    "document",
    "lists",
)
# The time limit each kind is held to. A Code Mode run has its own work limit.
# Starting and closing a session write, and so does issuing a token; holding
# them to the limit of a light read is a choice of this runner, the stricter one.
LIMITS = {
    "turn_answer": "search",
    "turn_retrieval": "search",
    "session": "light",
    "original": "light",
    "search": "search",
    "fact_read": "light",
    "append": "write",
    "code_mode": None,
    "document": "write",
    "lists": "light",
}
# A Code Mode run: one sealed table for each tenant and one program over it.
# The program counts the rows that are ready, and the runner knows how many.
COMPUTE = "/mcp/evidence"
MCP = {
    "Accept": "application/json, text/event-stream",
    "MCP-Protocol-Version": "2026-07-28",
    "Mcp-Method": "tools/call",
    "Mcp-Name": "compute_evidence",
}
# The refusals that say that Code Mode is not offered: the endpoint is not
# served, the set is not granted or not served, the switch is off.
OFF = (
    (404, ""),
    (403, "mcp-set-not-granted"),
    (404, "mcp-set-unavailable"),
    (403, "mcp-tool-unavailable"),
)
# The ID of the one call in each request to the tool.
RPC = 1
TABLE_ROWS = 1000
PROGRAM = '(rows) => rows.filter((r) => r.state === "ready").length'
VARIANTS = (
    "each kind alone",
    "hot tenant and even spread",
    "hot lineage and spread over 16",
    "request quota on and off",
    "audit count and sudden stops",
    "1, 2, 4 and 8 Servers",
    "one tenant alone",
)


def variants(name):
    """The seven variants of a level. Extra large adds 16 Servers to the sixth."""
    more = {"1, 2, 4 and 8 Servers": "1, 2, 4, 8 and 16 Servers"}
    return tuple(more.get(v, v) if name == "level-xl" else v for v in VARIANTS)


# The runs a variant consists of, by the value of --variant. The runner sets
# what it can change by itself: the mix, the spread over tenants and over
# lineages. What only the installation can change (the request quota, a sudden
# stop, the number of Servers) is declared by the operator, and the receipt says
# that the runner did not check it.
DECLARED = "declared by the operator, not checked by the runner"
CONFIGURED = "configured number checked by the runner, the Servers taking part not"
UNCHECKED = "the configured number was not confirmed by the runner"
VARIANT_RUNS = {
    **{f"only-{k}": (VARIANTS[0], None) for k in KINDS},
    "even-tenants": (VARIANTS[1], None),
    "hot-lineage": (VARIANTS[2], None),
    "16-lineages": (VARIANTS[2], None),
    "quota-on": (VARIANTS[3], DECLARED),
    "quota-off": (VARIANTS[3], DECLARED),
    "audit-stop": (VARIANTS[4], DECLARED),
    **{f"servers-{n}": (VARIANTS[5], CONFIGURED) for n in (1, 2, 4, 8, 16)},
    "one-tenant": (VARIANTS[6], None),
}


def servers(case):
    """How many Servers the installation must be configured with: one, or the
    number that a servers-N run names."""
    run = case.get("variant") or ""
    if run.startswith("servers-"):
        return int(run.removeprefix("servers-"))
    return case.get("servers", 1)


def vary(case, run):
    """One run of a variant: the level's case with that one thing changed."""
    if run not in VARIANT_RUNS or run == "servers-16" and case["name"] != "level-xl":
        raise ValueError("unknown variant run")
    case = dict(case, variant=run)
    tenants = case["tenants"]
    if run.startswith("only-"):
        kind = run.removeprefix("only-")
        if not case["mix"][kind]:
            raise ValueError("the run would send nothing")
        case["mix"] = {k: v if k == kind else 0 for k, v in case["mix"].items()}
    elif run in ("even-tenants", "one-tenant"):
        # With one tenant the level's own run is this run already.
        if tenants == 1:
            raise ValueError("the level has one tenant")
        # No share means no hot tenant: the tenants take turns.
        case["hot_tenant_percent"] = 100 if run == "one-tenant" else None
    elif run in ("hot-lineage", "16-lineages"):
        case["lineage_spread"] = 1 if run == "hot-lineage" else 16
        if case["lineages"] // tenants < case["lineage_spread"]:
            raise ValueError("too few lineages for this run")
    return case


# Where the fixture differs from the level it stands for.
# What `munarium_gate_reads_total` counts: how a Server read a lineage for the
# checks of an append. A level is measured with reads by key alone.
READS = ("keyed", "whole", "equal", "different")
NOT_ASKED = "no Server was asked how it reads facts and checks appends"
NOT_KEYED = {
    "unchecked": "fact reads read whole lineages: stored claims are not checked yet",
    "unknown": "the Server does not say how it checks appends",
    "process": "no process of its own answered for the Server before and after the windows",
    "different": "a read by key differed from the whole read",
    "other": "appends were not checked by key alone",
    "none": "no append was checked by this Server in the windows",
}
# What every receipt of a level says of the run. A note keeps no run from
# showing its level; it belongs to every sentence that is written about one.
NOTES = (
    (
        "a document has ten passages whatever its size: the fixture can show upload, "
        "storage and reading of originals at the size of the run, and of indexing "
        "the work of ten passages a document"
    ),
    "lineages and facts are written through the API, not built in place",
    "answers come from the stand-in of the runner: no result holds the time of an answering model",
)
VECTOR_NOTE = (
    "learned vectors and scores come from the stand-in of the runner, not from a "
    "model: the run shows the Server and the database with vectors of that "
    "size, and neither the quality of answers nor the time of a model"
)
# What a run without them does not show.
NO_VECTORS = (
    "no collection with learned vectors: the run shows nothing of searches with them"
)
NO_RENEWAL = "no build of learned vectors within the sustained window"
# Only a divided case has so few collections.
TURN_LIMIT = "a tenant with fewer public collections than a turn searches has turns over all it has"
# A fixture file that an earlier form of this tool wrote. Its collections are
# spread over the tenants in another way, so no run of this tool uses it.
OLDER = "fixture of an older layout"
# Learned vectors belong to the address of their source, so another address
# would leave the built ones unfit.
MOVED = "fixture with learned vectors from another address of the stand-in"
OTHER_VECTORS = "fixture with learned vectors of another kind of stand-in"
# What a run on a fixture of an earlier run does not see.
REUSE_LIMIT = (
    "facts of earlier runs below the newest 50 of each lineage are not read again"
)
LEVEL_OBJECTIVES = (
    "success_per_mille",
    "light_p95_ms",
    "search_p95_ms",
    "write_p95_ms",
    "lost_audit",
    "failed_assertions",
)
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


def goal(key, value):
    if (
        type(value) not in (int, float)
        or not 0 <= value < 1e12
        or key in ("lost_audit", "failed_assertions")
        and value != 0
        or key == "success_per_mille"
        and value > 1000
    ):
        raise ValueError("invalid objective")


def check_levels(rows):
    keys(rows, LEVELS)
    plain = (
        *LEVEL_SIZES,
        *LEVEL_SHAPE,
        "vector_collections",
        "hot_tenant_percent",
        "seconds",
        "peak_seconds",
        "peak_factor",
    )
    for row in rows.values():
        keys(row, (*plain, "vectors_in_largest", "mix", "query_mix", "objectives"))
        keys(row["mix"], KINDS)
        keys(row["query_mix"], WORD_KINDS)
        shares = row["query_mix"].values()
        if any(type(v) is not int or v < 0 for v in shares) or sum(shares) != 100:
            raise ValueError("invalid shares of words")
        keys(row["objectives"], LEVEL_OBJECTIVES)
        for value in (*(row[k] for k in plain), *row["mix"].values()):
            if type(value) is not int or value < 1:
                raise ValueError("invalid size")
        t, u, c, d, h, n, f, big, wide = (row[k] for k in LEVEL_SIZES)
        share = row["hot_tenant_percent"]
        if (
            u < 2 * t
            or c < 2 * t
            or d < c
            or h != d * 10
            or n < t
            or f < big + n - 1
            or wide % 10
            or wide * c < h
            or wide > h - 10 * (c - 1)
            or share > 100
            or (t == 1) != (share == 100)
            or sum(row["mix"].values()) % 1000
            or type(row["vectors_in_largest"]) is not bool
            or len(
                arranged(dict(row, tenant_share=share, vector_documents=d // c)).learned
            )
            != row["vector_collections"]
        ):
            raise ValueError("inconsistent workload")
        for k, v in row["objectives"].items():
            goal(k, v)


def shared(total, tenants, share, least, first=0):
    """`total` things among the tenants of a level. The first tenant gets
    `share` percent of them, the others share the rest evenly, and every
    tenant has at least `least` and the first at least `first`, as far as
    the total goes."""
    others = tenants - 1
    if not others:
        return [total]
    top = min(max(total * share // 100, least, first), total - least * others)
    base, extra = divmod(total - top, others)
    return [top] + [base + int(i < extra) for i in range(others)]


class Layout:
    """Where the collections and the documents of a level's fixture are.

    The collections are spread like the load: the first tenant has the share
    of them that it has of the requests, and the others share the rest
    evenly. Every tenant has at least the public collections that a turn
    searches and its private one, which is its last; in a divided case with
    too few collections for that, two is the least. The places count the
    collections of all tenants in their order. Place 0 is the largest
    collection, and it belongs to the first tenant.

    The collections with learned vectors are spread in the same way, and the
    first tenant has one where there is any and it has room. They are
    public: the first ones of each tenant, after the largest collection
    unless the level counts it among them. What a tenant cannot hold of its
    part goes to the tenants that have room, one each in their order. A case
    with fewer public collections than that has as many as fit, so a divided
    case may have fewer, or none; the number that is laid out gives the same
    layout again.

    The documents fill the largest collection first. Then every other
    collection with learned vectors gets `each` documents, the mean of a
    collection of the level at full size, and the remaining documents are
    spread over the rest. That size holds only where no collection becomes
    larger than the largest one and none stays without a document. In a
    divided case where it does not, every collection but the largest gets
    an even part of what the largest leaves, with learned vectors or not.
    """

    def __init__(
        self, tenants, collections, documents, wide, vectors, among, each, share, turn
    ):
        need = turn + 1 if collections >= tenants * (turn + 1) else 2
        self.cols = shared(collections, tenants, share, need)
        self.starts = [sum(self.cols[:i]) for i in range(tenants)]
        # The public collections of each tenant that may have them.
        room = [n - 1 - int(not i and not among) for i, n in enumerate(self.cols)]
        parts = [
            min(part, free)
            for part, free in zip(shared(vectors, tenants, share, 0, 1), room)
        ]
        left = min(vectors, sum(room)) - sum(parts)
        while left:
            for i in range(tenants):
                if left and parts[i] < room[i]:
                    parts[i] += 1
                    left -= 1
        self.learned = []
        for i, (start, part) in enumerate(zip(self.starts, parts)):
            first = start + int(not i and not among)
            self.learned += range(first, first + part)
        held = set(self.learned)
        self.fixed = [place for place in self.learned if place]
        self.rest = [p for p in range(1, collections) if p not in held]
        self.wide = wide // 10
        # What the size of the level leaves for the collections without
        # learned vectors: at least a document for each, and no more for
        # each than the largest collection has.
        plain = len(self.rest)
        spare = documents - self.wide - each * len(self.fixed)
        if each <= self.wide and plain <= spare <= self.wide * plain:
            self.each = each
        else:
            self.each, self.rest = 0, list(range(1, collections))

    def place(self, n):
        """The place of document `n` of the build."""
        n -= self.wide
        if n < 0:
            return 0
        n -= self.each * len(self.fixed)
        if n < 0:
            return self.fixed[n % len(self.fixed)]
        return self.rest[n % len(self.rest)]

    def learned_of(self, i):
        """Which collections of tenant `i` have learned vectors, by their
        number in the tenant."""
        start, count = self.starts[i], self.cols[i]
        return [p - start for p in self.learned if start <= p < start + count]


@functools.lru_cache(maxsize=16)
def layout_of(*sizes):
    return Layout(*sizes)


def arranged(case):
    """The layout of a level case. The share of the first tenant is the one
    of the level, also in a variant run that sends the load otherwise: the
    runs of a level use one fixture."""
    return layout_of(
        case["tenants"],
        case["collections"],
        case["documents"],
        case["largest_collection"],
        case["vector_collections"],
        case["vectors_in_largest"],
        case["vector_documents"],
        case["tenant_share"],
        case["turn_collections"],
    )


def read(raw=None, *, levels=False):
    """The workload file. A file of schema 1 without level cases still loads."""
    root = json.loads(
        FILE.read_bytes() if raw is None else raw, object_pairs_hook=unique
    )
    known = levels or isinstance(root, dict) and "levels" in root
    keys(root, ("schema", "seed", "cases", *(("levels",) if known else ())))
    keys(root["cases"], NAMES)
    if (
        type(root["schema"]) is not int
        or root["schema"] != 1
        or type(root["seed"]) is not int
    ):
        raise ValueError("unknown schema or seed")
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
            else:
                goal(k, v)
    if known:
        check_levels(root["levels"])
    return root


def load(name, raw=None):
    root = read(raw)
    if name not in NAMES:
        raise ValueError("unknown workload")
    return dict(
        root["cases"][name], name=name, seed=root["seed"], schema=root["schema"]
    )


def load_level(
    name,
    raw=None,
    *,
    divide=1,
    seconds=None,
    peak_seconds=None,
    variant=None,
    document_kb=None,
    turn_collections=None,
    generators=1,
):
    """A level with its sizes and rates as parameters.

    Dividing them or shortening a window gives a shape of the level: the ratios
    stay and the receipt says that no level is shown. So does another size of
    the documents or another number of collections for a turn. A variant run
    changes one thing of the case and shows no level by itself either.
    """
    root = read(raw, levels=True)
    if name not in LEVELS or type(divide) is not int or divide < 1:
        raise ValueError("unknown level or divisor")
    row = root["levels"][name]
    t = row["tenants"]
    case = dict(row, mix={k: v // divide for k, v in row["mix"].items()})
    case["users"] = max(2 * t, row["users"] // divide)
    case["collections"] = max(2 * t, row["collections"] // divide)
    case["documents"] = max(case["collections"], row["documents"] // divide)
    case["chunks"] = case["documents"] * 10
    case["lineages"] = max(t, row["lineages"] // divide)
    case["largest_lineage"] = max(1, row["largest_lineage"] // divide)
    case["facts"] = max(
        case["largest_lineage"] + case["lineages"] - 1, row["facts"] // divide
    )
    if case["lineages"] == 1:
        case["largest_lineage"] = case["facts"]
    # The largest collection is never smaller than the mean, and it leaves
    # every other collection a document.
    mean = -(-case["documents"] // case["collections"]) * 10
    case["largest_collection"] = min(
        max(mean, row["largest_collection"] // divide // 10 * 10),
        case["chunks"] - 10 * (case["collections"] - 1),
    )
    for key, value in (("seconds", seconds), ("peak_seconds", peak_seconds)):
        if value is not None:
            if type(value) is not int or value < 1:
                raise ValueError("invalid duration")
            case[key] = value
    case["stated"] = {key: row[key] for key in LEVEL_SHAPE}
    for key, value in zip(LEVEL_SHAPE, (document_kb, turn_collections)):
        if value is not None:
            if type(value) is not int or value < 1:
                raise ValueError("invalid size")
            case[key] = value
    # The smallest document holds its ten passages and nothing else.
    document(root["seed"], 0, case["document_kb"])
    # A variant run changes the share of the load and not the fixture. A
    # collection with learned vectors has the mean number of documents of
    # the level at full size, also in a divided case, and a divided case has
    # such collections as far as they fit.
    case["tenant_share"] = row["hot_tenant_percent"]
    case["vector_documents"] = row["documents"] // row["collections"]
    case["vector_collections"] = max(1, row["vector_collections"] // divide)
    case["vector_collections"] = len(arranged(case).learned)
    # Processes that write the fixture side by side. It is no size of the
    # level: the fixture is the same whatever their number.
    if type(generators) is not int or not 1 <= generators <= 64:
        raise ValueError("invalid number of generators")
    case["generators"] = generators
    case = dict(
        case,
        name=name,
        seed=root["seed"],
        schema=root["schema"],
        divided_by=divide,
        full_seconds=[row["seconds"], row["peak_seconds"]],
    )
    if variant is None:
        return case
    case = vary(case, variant)
    if not any(
        count
        for phase in ("sustained", "peak")
        for kind, count in planned(case, phase)[0].items()
    ):
        raise ValueError("the run would send nothing")
    return case


def lineage_sizes(case):
    """How many facts each lineage of a level gets, the largest first."""
    count, big = case["lineages"], case["largest_lineage"]
    rest, extra = divmod(case["facts"] - big, count - 1) if count > 1 else (0, 0)
    return [big if count > 1 else case["facts"]] + [
        rest + int(i < extra) for i in range(count - 1)
    ]


def passages(seed, n):
    """The ten passages of a document. Each stays below the 256 characters of
    a para@1 chunk, so a document gives ten chunks."""
    return [
        f"Parcel {piece} folio {n:06d} orchard cedar harvest. Route "
        + sha(f"{seed}/{n}/{piece}".encode())
        + " carries fictional seed stock to the eastern greenhouse for inspection and cataloguing."
        for piece in range(10)
    ]


def document(seed, n, kb=None):
    """The document of a number: plain text with a blank line between its
    passages, or with `kb` a Word file of that many thousand bytes."""
    if kb is None:
        return "\n\n".join(passages(seed, n)).encode()
    return word(passages(seed, n), kb * 1000, f"{seed}/{n}")


DOCX = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
XML = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
WORD_PARTS = (
    (
        "[Content_Types].xml",
        XML
        + '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Default Extension="bin" ContentType="application/octet-stream"/>'
        '<Override PartName="/word/document.xml" ContentType="'
        + DOCX
        + '.main+xml"/></Types>',
    ),
    (
        "_rels/.rels",
        XML
        + '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" '
        'Target="word/document.xml"/></Relationships>',
    ),
)


def word(texts, size, salt):
    """A Word file of exactly `size` bytes with one paragraph for each text.

    The Server reads the paragraphs of word/document.xml, and each becomes a
    passage. What is left of the size is one part of filler, as the pictures
    of a document are: bytes derived from `salt`, so every document has its
    own. The parts lie in the file as they are, without compression, with a
    fixed date and system, so that every machine writes the same bytes for a
    number. Deflate shortens a document of 500,000 bytes by less than half a
    percent; what a store does with the bytes at rest, the runner does not see.
    """
    body = (
        XML
        + '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>'
        + "".join(f"<w:p><w:r><w:t>{text}</w:t></w:r></w:p>" for text in texts)
        + "</w:body></w:document>"
    )

    def packed(filler):
        out = io.BytesIO()
        with zipfile.ZipFile(out, "w", zipfile.ZIP_STORED) as archive:
            parts = (*WORD_PARTS, ("word/document.xml", body))
            for name, part in (*parts, ("word/media/filler.bin", filler)):
                info = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
                info.create_system = 0
                archive.writestr(info, part)
        return out.getvalue()

    room = size - len(packed(b""))
    if room < 0:
        raise ValueError("the document size does not hold ten passages")
    return packed(hashlib.shake_256(salt.encode()).digest(room))


def words(seed, n):
    """A query that names one document: its folio and the route of its first
    passage."""
    return f"folio {n:06d} " + sha(f"{seed}/{n}/0".encode())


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


class Unstarted(Exception):
    """A scheduled request that did not begin: what it needs was not there in time."""


def require(ok, rule):
    if not ok:
        raise Broken(rule)


def tool_record(status, data):
    """The audit record of one tool call: the status it carries, whether
    there must be one, and the slug of a refusal that the tool returned.

    A call that the endpoint refuses has none. A refusal that the tool returns
    inside a good answer is recorded with the status of the refusal when the
    tool had begun its record, and not at all when it refused before that: the
    switch, the set or the credential. A call that the tool answered has a
    record with the status of the answer.
    """
    if status >= 300:
        return status, False, None
    _, inner, slug = tool_reply(data)
    return (inner, False, slug) if slug else (status, True, None)


def tool_reply(data):
    """The parts of a good HTTP answer to the one tool call of a request: its
    content, and for a refusal that the tool returned its status and slug.
    Anything else is no answer to the call and fails with the rule `compute`."""
    result = data.get("result") if isinstance(data, dict) else None
    require(
        isinstance(result, dict)
        and data.get("jsonrpc") == "2.0"
        and type(data.get("id")) is int
        and data["id"] == RPC
        and "error" not in data
        and isinstance(result.get("structuredContent"), dict)
        and type(result.get("isError", False)) is bool,
        "compute",
    )
    content = result["structuredContent"]
    if not result.get("isError", False):
        return content, None, None
    meta = result.get("_meta")
    slug = meta.get("io.munarium/problem") if isinstance(meta, dict) else None
    status = content.get("status")
    require(type(status) is int and isinstance(slug, str) and slug, "compute")
    return content, status, slug


def table(seed, tenant):
    """The table of a tenant's Code Mode runs, and how many of its rows are ready."""
    states = ["ready" if n % 3 else "idle" for n in range(TABLE_ROWS)]
    rows = [f'"orchard{seed}-{tenant}-{n}","{s}"\n' for n, s in enumerate(states)]
    return ('"station","state"\n' + "".join(rows)).encode(), states.count("ready")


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


def attempt(row, phase, began, request):
    """One started request and the single outcome it is counted under."""
    row["outcome"] = "failed"
    row["start"] = began
    try:
        duration = request()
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


def offer(rows, phase, sequence, rate, seconds, request):
    """Each deadline belongs to the original schedule, even after a stall."""
    start = clock()
    slots = []

    def run(row, i, due):
        began = clock()
        row["delay_ms"] = max(0, began - due) * 1000
        if began - due >= 1 / rate:
            return
        attempt(row, phase, began, lambda: request(row["tenant"], i))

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


def planned(case, phase):
    """Whole requests of each kind in one window of a level, and its length."""
    seconds, factor = (
        (case["peak_seconds"], case["peak_factor"])
        if phase == "peak"
        else (case["seconds"], 1)
    )
    return {k: case["mix"][k] * factor * seconds // 1000 for k in KINDS}, seconds


def timetable(counts, seconds):
    """Every kind evenly spaced at its own rate, merged into one order."""

    def times(order, kind, count):
        for j in range(count):
            yield (2 * j + 1) * seconds / (2 * count), order, kind, j

    return heapq.merge(*(times(i, k, counts.get(k, 0)) for i, k in enumerate(KINDS)))


def offer_mix(rows, phase, counts, seconds, workers, place, request, start=None):
    """Offer a level's mix. A request that cannot start on time is not sent late.

    `request(row, latest)` is a context that finds what the request depends on
    before `latest`, or raises Unstarted. Such a row stays not started and says
    why. The window is waited out; the time the last answers took after it is
    returned beside it. The window begins at `start`, or now.
    """
    start = clock() if start is None else start
    slack = seconds / max(1, sum(counts.values()))
    slots = []

    def run(row, due):
        latest = due + slack
        try:
            with request(row, latest) as send:
                began = clock()
                row["delay_ms"] = max(0, began - due) * 1000
                if began < latest:
                    attempt(row, phase, began, send)
        except Unstarted as e:
            row["unavailable"] = str(e)
            row["delay_ms"] = max(0, clock() - due) * 1000

    with ThreadPoolExecutor(max_workers=workers) as pool:
        for offset, _, kind, j in timetable(counts, seconds):
            row = {
                "id": len(rows),
                "phase": phase,
                "kind": kind,
                "tenant": place(j),
                "outcome": "not_started",
                "due_s": round(offset, 3),
            }
            rows.append(row)
            due = start + offset
            now = clock()
            if now > due + slack:
                row["delay_ms"] = (now - due) * 1000
                continue
            if due > now:
                time.sleep(due - now)
            slots.append(pool.submit(run, row, due))
        rest = start + seconds - clock()
        if rest > 0:
            time.sleep(rest)
        closed = clock()
        for future in slots:
            future.result()
    return closed - start, clock() - closed


# Seconds of one interval of the counts of a window.
INTERVAL = 10
COUNTS = ("planned", "started", "failed", "not_started", "late")


def intervals(rows, phase, seconds):
    """For each kind, what every ten seconds of a window planned, started and
    lost, by the time at which each request was due. A request that did not
    start because something that it needs was missing is not started; one
    that the load side itself was too late for is counted as late as well."""
    size = math.ceil(seconds / INTERVAL)
    found = {}
    for row in rows:
        if row["phase"] != phase or "due_s" not in row:
            continue
        held = found.setdefault(row["kind"], {name: [0] * size for name in COUNTS})
        at = min(size - 1, int(row["due_s"] // INTERVAL))
        held["planned"][at] += 1
        if row["outcome"] == "not_started":
            held["not_started"][at] += 1
            held["late"][at] += "unavailable" not in row
        else:
            held["started"][at] += 1
            held["failed"][at] += row["outcome"] != "completed"
    return found


class Progress(threading.Thread):
    """Writes every ten seconds where a run is, for the script beside it."""

    def __init__(self, path, data):
        super().__init__(daemon=True)
        self.path, self.data = path, data
        self.stop = threading.Event()

    def write(self):
        rows = list(self.data["raw"])
        note = {
            "utc": utc(time.time()),
            "stage": self.data.get("stage"),
            "windows": {
                name: window.get("started_utc")
                for name, window in list(self.data["phases"].items())
            },
            "offered": len(rows),
            "outcomes": Counter(row["outcome"] for row in rows),
        }
        part = self.path.with_name(self.path.name + ".part")
        try:
            part.write_bytes(canonical(note) + b"\n")
            os.replace(part, self.path)
        except OSError:
            # A reader that holds the file delays one note and ends no run.
            pass

    def run(self):
        while not self.stop.wait(INTERVAL):
            self.write()


def utc(seconds):
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(seconds))


def loss_record(path, wait):
    """What the script that caused a loss wrote of it, once the repair has
    ended: when the machine was lost, when it returned and when the
    installation was whole again. None where no record with the three times
    in that order came in time."""
    end = clock() + wait
    while True:
        try:
            held = json.loads(path.read_bytes(), object_pairs_hook=unique)
            times = {
                name: calendar.timegm(time.strptime(held[name], "%Y-%m-%dT%H:%M:%SZ"))
                for name in ("lost_utc", "returned_utc", "repaired_utc")
            }
            if sorted(times.values()) == list(times.values()):
                return held, times
        except (OSError, ValueError, TypeError, KeyError):
            pass
        if clock() >= end:
            return None, {}
        time.sleep(1)


# What a read of the reading back can fail by. It is said for its item and
# the next one is read.
UNREAD = (
    Broken,
    Problem,
    OSError,
    http.client.HTTPException,
    ValueError,
    LookupError,
    TypeError,
    AttributeError,
)


def read_back(level, held):
    """What the windows wrote, read back by identity. Each part is filled in
    `held` as it is read, so a reading that ends early keeps what it showed.

    The audit records of these reads belong to no window. They are looked up
    apart, after those of the windows, and change no grade of the windows.
    """
    held["appends"], held["documents"] = {}, {}
    appends_read_back(level, held["appends"])
    documents_read_back(level, held["documents"])
    unrecorded, differs = 0, False
    for t in level.tenants:
        absent = {}
        try:
            level.client.drain(t.manager, level.patience, absent)
        except UNREAD:
            # A record that differs from its read. Nothing of these reads is
            # left for the audit of the run.
            differs = True
            idx = t.manager[2]
            for awaited in (
                level.client.pending,
                level.client.maybe,
                level.client.named,
            ):
                awaited[idx].clear()
        unrecorded += len(absent)
    held["read_back_without_audit"] = unrecorded
    held["read_back_audit_differs"] = differs
    held["read_back_complete"] = True


def appends_read_back(level, result):
    """Every append of the windows, by lineage and sequence with its key.

    The newest facts of a lineage are read once, as many as its writer sent in
    the windows and one more: nothing else writes to it. Every acknowledged
    one must be there under its sequence number. One without a reply may be
    there or not; a fact above the ones of before the windows that this run
    did not send, or one key twice, is wrong.
    """
    result.update(
        dict.fromkeys(
            ("acknowledged", "read_back", "unanswered", "unanswered_present"), 0
        ),
        missing=[],
        wrong=[],
        unread=[],
    )
    for (i, lineage), held in sorted(level.wrote["appends"].items()):
        t = level.tenants[i]
        sent, acked, before = held["sent"], held["acknowledged"], held["before"]
        result["acknowledged"] += len(acked)
        open_keys = sent - set(acked.values())
        result["unanswered"] += len(open_keys)
        found, keys, wrong = {}, set(), []
        try:
            path = f"/v1/versions/{lineage}/facts?limit={len(sent) + 1}"
            facts = t.call(t.rw, path, timeout=120)["facts"]
            require(isinstance(facts, list), "facts")
            for row in facts:
                seq, key = row.get("seq"), row.get("key")
                require(type(seq) is int, "facts")
                if seq <= before:
                    continue
                if key not in sent or key in keys or row.get("status") != "accepted":
                    wrong.append([lineage, seq, key])
                keys.add(key)
                found[seq] = key
        except UNREAD as e:
            why = str(e)[:200] or type(e).__name__
            # What whoever closes the verdict has to find there.
            result["unread"].append(
                {
                    "tenant": i,
                    "tenant_name": t.name,
                    "lineage": lineage,
                    "why": why,
                    "before": before,
                    "acknowledged": sorted([seq, key] for seq, key in acked.items()),
                    "unanswered": sorted(open_keys),
                }
            )
            continue
        result["wrong"] += wrong
        for seq, key in sorted(acked.items()):
            if found.get(seq) == key:
                result["read_back"] += 1
            else:
                result["missing"].append([lineage, seq, key])
        result["unanswered_present"] += len(open_keys & keys)


def documents_read_back(level, result):
    """Every document that the windows sent, by name and digest.

    An accepted one that the index version in use holds is read as an original
    through the Server and must have its digest. The Server gives no original
    for one that is in no such version, nor may a user of the run read the
    private collection: those are listed for the script, which checks their
    binding and stored bytes, and so is every upload that got no reply. One
    that answers with other bytes is wrong; one that could not be read for
    another reason is unread, which says nothing of the document.
    """
    result.update(
        accepted=0, read_back=0, listed=[], unanswered=[], wrong=[], unread=[]
    )
    versions = {}
    for i, col, number, reply in level.wrote["documents"]:
        t = level.tenants[i]
        path = t.path(col, number)
        entry = {"tenant": i, "tenant_name": t.name, "name": path}
        if not reply:
            digest = sha(document(t.seed, number, t.kb))
            result["unanswered"].append(dict(entry, digest=digest))
            continue
        entry.update(reply)
        source, digest = reply["source_id"], reply["digest"]
        result["accepted"] += 1
        if col == t.cols[-1]:
            result["listed"].append(dict(entry, why="private collection"))
            continue
        try:
            if (i, col) not in versions:
                # The version in use, asked for without the checks and the
                # counts of the searches of the mix.
                actor = t.reader(t.readers[0][1], 3600)
                body = {"collection": col, "query": QUERY, "top_k": 1}
                envelope = t.call(actor, SEARCH, body)["envelope"]
                versions[i, col] = actor, envelope["index_version"]
            actor, version = versions[i, col]
            url = (
                f"/v1.2/collections/{t.ident(col)}/originals/{source}/{digest}?"
                + urlencode({"index_version": version})
            )
            status, blob, stated = t.call(actor, url, raw=True)
        except UNREAD as e:
            if isinstance(e, Problem) and e.status == 404 and (i, col) in versions:
                result["listed"].append(dict(entry, why="not in the version in use"))
            else:
                why = str(e)[:200] or type(e).__name__
                result["unread"].append(dict(entry, why=why))
            continue
        if status == 200 and stated == digest and sha(blob) == digest:
            result["read_back"] += 1
        else:
            result["wrong"].append(entry)


# What this runner cannot see of a loss.
LEFT_TO_THE_SCRIPT = (
    "the record shows that the machine stopped, and any promotion",
    "the facts and the originals from before the loss are the same after the repair",
    "every listed and unread document was acknowledged and is there as sent",
    (
        "every acknowledged append of an unread lineage is there under its sequence"
        " number and key, and above its `before` there is no key twice and none that"
        " is neither acknowledged nor unanswered"
    ),
    "every unanswered upload is wholly there or wholly absent",
    "the repair ended: the store is whole and commits wait for the standby again",
)


def loss_verdict(case, data, missing):
    """What this runner can say of a run with a loss. It can show that the run
    did not pass. It never says "passed": the conditions of LEFT_TO_THE_SCRIPT
    are closed by the script that caused the loss, or by a person. The ordinary
    grade stays beside the verdict and does not decide."""
    held = data["loss"]
    rows = [row for row in data["raw"] if "due_s" in row]
    record, times = held.get("record"), held.pop("times", {})
    last = {}
    for kind in KINDS:
        mine = [row for row in rows if row["kind"] == kind]
        started = [row for row in mine if row["outcome"] != "not_started"]
        failed = [row for row in started if row["outcome"] != "completed"]
        if failed:
            at = max(failed, key=lambda r: (r["phase"] == "peak", r["due_s"]))
            from_s = int(at["due_s"] // INTERVAL) * INTERVAL
            last[kind] = {"phase": at["phase"], "from_s": from_s}
        else:
            last[kind] = "no failure" if started else "no request"
    held["last_failure"] = last
    conditions = {}

    # From the ten seconds of the window in which the loss fell to the end of
    # the peak: no request that the load program was too late for, and in
    # every ten seconds with a planned request at least one that started.
    window = data["phases"].get("sustained", {})
    peak = data["phases"].get("peak", {})
    kept = "open"
    if "lost_utc" in times and "started_s" in window and "started_s" in peak:
        into = times["lost_utc"] - window["started_s"]
        first = int(max(0, into) // INTERVAL) * INTERVAL
        after = [r for r in rows if r["phase"] == "peak" or r["due_s"] >= first]
        late = sum(
            r["outcome"] == "not_started" and "unavailable" not in r for r in after
        )
        intervals_of = {}
        for r in after:
            at = (r["phase"], int(r["due_s"] // INTERVAL) * INTERVAL)
            intervals_of[at] = intervals_of.get(at) or r["outcome"] != "not_started"
        idle = sorted([*at] for at, begun in intervals_of.items() if not begun)
        held["from_the_loss"] = {
            "late": late,
            "unavailable": sum("unavailable" in r for r in after),
            "intervals_without_a_start": idle,
        }
        within = 0 <= into < window["seconds"]
        kept = "met" if within and after and not late and not idle else "not met"
    conditions["load_kept_up"] = kept

    checks = data.get("append_checks") or []
    conditions["ran_to_the_end"] = "met" if data["state"] == "complete" else "not met"
    conditions["answers_right"] = (
        "not met"
        if any("rule" in row for row in rows) or any(c["different"] for c in checks)
        else "met"
    )

    appends, documents = held.get("appends", {}), held.get("documents", {})
    if data.get("answered_without_audit") or data.get("failure") == "audit":
        read = "not met"
    elif not record:
        # What was read before a repair was recorded settles nothing.
        read = "open"
    elif (
        not held.get("read_back_complete")
        or appends["missing"]
        or appends["wrong"]
        or documents["wrong"]
        or held.get("read_back_without_audit")
        or held.get("read_back_audit_differs")
    ):
        read = "not met"
    elif (
        appends["unread"]
        or documents["unread"]
        or documents["listed"]
        or documents["unanswered"]
    ):
        read = "open"
    else:
        read = "met"
    conditions["read_back"] = read

    # Every objective of every kind in the whole peak window. A run with the
    # words of the worst case says nothing of it, whether it met them or not.
    if any(e.get("what") == "queries" for e in missing):
        conditions["peak_meets_objectives"] = "open"
    elif data["state"] != "complete" or any(
        e.get("phase") == "peak" and e.get("what") != "kind" for e in missing
    ):
        conditions["peak_meets_objectives"] = "not met"
    elif any(
        e.get("what") in ("size", "duration")
        or (e.get("phase"), e.get("what")) == ("peak", "kind")
        for e in missing
    ):
        conditions["peak_meets_objectives"] = "open"
    else:
        conditions["peak_meets_objectives"] = "met"
    held["conditions"] = conditions
    held["verdict"] = "not passed" if "not met" in conditions.values() else "open"
    held["left_to_the_script"] = list(LEFT_TO_THE_SCRIPT)


SEARCH = "/v1.2/search"
QUERY = "orchard cedar harvest"
# The reason that the Server records with a promotion or a switch of the runner.
PARTS_REASON = "capacity level served from index parts"
# What the Server says when search Servers, or an expectation of the
# operator, still have to open an index. It is asked again.
NOT_OPEN = ("try again in a minute", "Prewarm first", "Promotion waits")
# Search Servers open a version that was never in use only for an activation
# that waits, so the build in the window could not be put into use there.
SEARCH_SERVERS = "parts with learned vectors on an installation with search Servers"
# The words of one search or turn of a level, by how many passages hold them:
# a document's folio and route are in at most its ten passages, the number of a
# passage is in a tenth of all, and "folio" is in every one. `every` is QUERY,
# whose three words are each in every passage.
WORD_KINDS = ("rare", "tenth", "common")
WORST_WORDS = (
    "every search and turn asked for words of every passage: the worst case, "
    "which is reported and decides nothing"
)
# What a turn says of the scores of a collection with too few passages among
# its first ones.
FEW = ("not_applicable", "too_few_candidates")


def audit(call, manager, expected, wait=10, *, lost=None, maybe=None, deep=False):
    # A count alone could substitute another user's interaction for a lost one.
    # With `lost`, records still missing at the deadline are returned in it.
    # `maybe` holds refusals that need no record: the Server may have refused
    # before it wrote one. Where the pages read for the others show such a
    # record, it must agree, and its entry is taken out of `maybe`. Where they
    # show its admission, the request was admitted: its user must agree, and
    # its outcome is awaited from then on like that of any other request.
    # The pages of one pass are counted for both sets as they were at the
    # start, because the records of refusals fill pages as well.
    # The report is followed by its cursor: the older `before` is a time, and
    # records of one instant that fall on two pages would be skipped by it. It
    # is used only for a Server that offers no cursor. An entry without a status
    # is an admission whose outcome is not known yet; it proves nothing, so its
    # request stays awaited. An entry without a request ID is not ours.
    # `deep` is for records that may lie under any number of newer ones, as
    # those of one writer lie under those of the others: each pass reads
    # twice as many pages as the one before, so a record that is only late
    # is found near the top and an old one as far down as it lies, both
    # before the deadline.
    end = clock() + wait
    pending = dict(expected)
    pages = (len(pending) + len(maybe or ())) // 100 + 20
    first = True
    while pending or first and maybe:
        first = False
        step = {}
        for _ in range(pages):
            if deep and clock() >= end:
                break
            page = call(
                manager, "/v1/reports/audit?" + urlencode(dict(limit=200, **step))
            )
            for row in page["entries"]:
                key = row.get("request_id")
                if maybe and key in maybe:
                    if row.get("status") is None:
                        require(maybe[key][0] == row["uid"], "audit")
                        pending[key] = maybe.pop(key)
                    else:
                        require(maybe.pop(key) == (row["uid"], row["status"]), "audit")
                elif key in pending and row.get("status") is not None:
                    require(pending.pop(key) == (row["uid"], row["status"]), "audit")
            if not pending:
                break
            if page.get("next_cursor"):
                step = {"cursor": page["next_cursor"]}
            elif page.get("next_before") and "cursor" not in step:
                step = {"before": page["next_before"]}
            else:
                break
        if pending:
            if lost is not None and clock() >= end:
                lost.update(pending)
                break
            require(clock() < end, "audit")
            time.sleep(0.1)
            if deep:
                pages *= 2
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
        self.idents = {}
        self.counts = Counter()
        # Citations of hits in the collections every user may read, one for
        # each document, in the order in which the run first got them.
        self.cites = []
        self.known = set()
        self.guard = threading.Lock()
        # The tenant's name at the installation, and its table for Code Mode
        # runs or the reason why it has none.
        self.name = None
        self.table = "the tenant has no table"
        # Thousands of bytes of a document: a Word file, else plain text.
        self.kb = None
        # The collections of each runbook; a turn searches those of one.
        self.groups = [collections]
        # The collections that the level gives learned vectors, the ones of
        # them whose vectors were put into use again, the semantic space of
        # each, and the answers that came from an earlier index meanwhile.
        self.learned = []
        self.switches = {}
        self.spaces = {}
        self.priors = {}
        # Uploads to such a collection that no reply has answered: their
        # path and digest.
        self.pending = {}
        self.plain = 0
        # Searches of such a collection with too few hits for the scores.
        self.thin = 0
        # Turns in which such a collection had too few passages among the
        # first for the scores.
        self.unscored = 0
        # The index of each of them that was put into use.
        self.indexes = {}
        # Bytes of the documents in the uploads that were sent whole, bytes
        # of their base64 form, and bytes of the documents that the Server
        # accepted. A refused upload counts in the first two only.
        self.sent = [0, 0, 0]
        # Of an installation that serves from index parts, once its
        # collections are switched: the engines that answered the searches
        # of this tenant, as their replies said.
        self.engines = None

    def split(self, size):
        """One runbook for every `size` collections that all users may read.
        Those that are left over, fewer than `size`, belong to the last
        runbook, so that no turn searches fewer collections than the level
        says where a tenant has that many. So does the private collection."""
        public = self.cols[:-1]
        if size:
            groups = [public[k : k + size] for k in range(0, len(public), size)]
            if len(groups) > 1 and len(groups[-1]) < size:
                groups[-2:] = [groups[-2] + groups[-1]]
            groups[-1] = [*groups[-1], self.cols[-1]]
            self.groups = groups

    def path(self, col, n):
        return f"{col}/{n}.{'docx' if self.kb else 'txt'}"

    def verify(self, hits, env, col, cites=None):
        """The checks of one answer. Its citations go into `cites`, for the
        caller to keep once everything else of the answer has passed as well."""
        require(
            hits
            and env
            and env.get("index_version")
            and type(env.get("event_watermark")) is int,
            "provenance",
        )
        # A document whose upload no reply answered can be at the Server all
        # the same, and an index built later can name it.
        for path in env.get("source_paths", []):
            with self.guard:
                held = path in self.sources or path in self.pending
            require(
                path.startswith(col + "/") and held,
                "user"
                if path.startswith(self.cols[-1] + "/") and col != self.cols[-1]
                else "tenant",
            )
        for hit in hits:
            path = hit.get("source_path", "")
            with self.guard:
                source, sent = self.sources.get(path), self.pending.get(path)
            require(path.startswith(col + "/") and (source or sent), "tenant")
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
            # Of an upload without a reply the digest that was sent is known.
            named = (hit["source_id"], hit["source_content_hash"])
            require(
                source == named if source else sent == named[1],
                "provenance",
            )
            n = int(path.split("/")[-1].split(".")[0])
            require(
                hit.get("text") and hit["text"] in passages(self.seed, n),
                "provenance",
            )
            # Only a hit that passed gives such a document its source.
            if not source:
                with self.guard:
                    self.sources.setdefault(path, named)
                    self.pending.pop(path, None)
            if cites is not None and col != self.cols[-1]:
                cites.append((col, env["index_version"], n, *self.sources[path]))

    def keep(self, cites):
        """Keep the citations of an answer that passed, one for each document."""
        with self.guard:
            for cite in cites:
                if cite[:1] + cite[3:4] not in self.known:
                    self.known.add(cite[:1] + cite[3:4])
                    self.cites.append(cite)

    def switching(self, col, new):
        """From now the vectors of `col` are put into use again, with the
        index `new`: until that is done the Server may answer from the
        earlier index, from the one without learned vectors or from `new`."""
        with self.guard:
            self.switches[col] = {
                "old": self.indexes[col],
                "prior": self.priors[col],
                "new": new,
                "began": clock(),
                "ended": None,
            }

    def switched(self, col):
        with self.guard:
            self.switches[col]["ended"] = clock()

    def answered_by(self, col, index, learned, sent):
        """Whether learned vectors answered for `col`, by the index and what
        the answer says of its vectors, to a request sent at `sent`. False is
        the index without learned vectors while they were put into use
        again. Any other answer fails."""
        now = clock()
        with self.guard:
            switch = self.switches.get(col)
            current = self.indexes.get(col)
        if switch is None:
            require(learned and index == current, "vectors")
            return True
        ended = switch["ended"]
        # The request ran while the index in use was changed.
        across = now >= switch["began"] and (ended is None or sent <= ended)
        if not learned:
            require(across and index == switch["prior"], "vectors")
            return False
        require(
            (index == switch["new"] and now >= switch["began"])
            or (index == switch["old"] and (ended is None or sent <= ended)),
            "vectors",
        )
        return True

    def staged(self, cols, stages=(), env=None, envs=None, sent=None):
        """Whether an answer over `cols` used learned vectors, for each such
        collection in the index that was then in use. A search in one
        collection shows it in its envelope: the index, and vectors from an
        endpoint in the collection's space with the stand-in's number of
        values. The envelope does not say whether scores were applied. A
        turn names the stages of every such collection: the vectors as
        applied, and the scores as applied or as not applicable because too
        few of its passages were among the first of the turn, which is
        counted. While the vectors of a collection are put into use again,
        it may answer from the index without them: that answer is counted
        and does not fail."""
        mine = [col for col in cols if col in self.learned]
        if not mine:
            return False
        sent = clock() if sent is None else sent
        if env is not None:
            col = mine[0]
            source = env.get("provider_fingerprint") or ""
            space = self.spaces.get(col)
            learned = (
                source.startswith("endpoint/")
                and source.endswith(f"/{DIMENSIONS}")
                and space in (None, source.split("/")[1])
            )
            full = self.answered_by(col, env.get("index_version"), learned, sent)
        else:
            said = {(s.get("collection"), s.get("stage")): s for s in stages}
            full, few = True, False
            for col in mine:
                vectors = said.get((col, "embedding"), {})
                scores = said.get((col, "reranking"), {})
                applied = (vectors.get("applied"), vectors.get("state")) == (
                    True,
                    "ready",
                )
                if (scores.get("state"), scores.get("reason")) == FEW:
                    few = True
                else:
                    applied &= (scores.get("applied"), scores.get("state")) == (
                        True,
                        "ready",
                    )
                index = (envs or {}).get(col, {}).get("index_version")
                full &= self.answered_by(col, index, applied, sent)
            if full and few:
                with self.guard:
                    self.unscored += 1
        if not full:
            with self.guard:
                self.plain += 1
        return full

    def fitted(self, col, space):
        """Refuse a collection of a built fixture whose vectors or scores have
        another source than the one the fixture was built with."""
        held = self.bound(col)
        said = {s.get("stage"): s for s in held.get("stages") or []}
        vectors, scores = said.get("embedding", {}), said.get("reranking", {})
        require(
            held.get("provider_config") == self.cols[0] + "-vectors"
            and (held.get("embedding") or {}).get("model") == EMBED
            and (held.get("rerank") or {}).get("model") == RERANK
            and vectors.get("identity") == space
            and vectors.get("state") == scores.get("state") == "ready"
            # A stage that is only preferred can be left out of a search.
            and vectors.get("policy") == scores.get("policy") == "require",
            "fixture",
        )
        self.taught(col, held)
        self.spaces[col] = space

    def search(self, actor, col, pin=None, query=QUERY, *, timed=False, mark=None):
        body = {"collection": col, "query": query, "top_k": 4}
        if pin:
            body["index_version"] = pin
        if self.engines is not None:
            body["disclose_execution"] = True
        start = clock()
        result = self.call(actor, SEARCH, body)
        elapsed = (clock() - start) * 1000
        if self.engines is not None:
            engine = result.get("execution", {}).get("engine")
            with self.guard:
                self.engines[str(engine)] += 1
            require(engine == "datastore", "parts")
        env = result.get("envelope", {})
        hits = result.get("hits", [])
        # A citation is kept only when the whole answer has passed.
        cites = []
        self.verify(hits, env, col, cites)
        if not pin:
            learned = self.staged([col], env=env, sent=start)
            # The Server scores only two hits or more.
            if learned and len(hits) < 2:
                with self.guard:
                    self.thin += 1
            if mark:
                mark(learned)
        self.keep(cites)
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

    def apply(self, route, kind, spec, name=None):
        self.call(
            self.rw,
            "/v1/" + route,
            {
                "apiVersion": "munarium.ioka.io/v1",
                "kind": kind,
                "metadata": {"name": name or self.cols[0], "version": 1},
                "spec": spec,
            },
            yaml=True,
        )

    def provider(self, endpoint):
        """Where the answers of this run come from. The Server keeps one
        provider of a name, so a later run sets its own stand-in."""
        self.apply(
            "providers",
            "ProviderConfig",
            {
                "provider": "ollama",
                "endpoint": endpoint,
                "models": {"complete": ["orchard"], "fast": "orchard"},
            },
        )

    def vectors(self, endpoint):
        """Where the learned vectors and the scores of this tenant come
        from: the stand-in, declared as what it is. The Server must have
        found it fit before anything is built with it. The name and the
        text are the same in every run on a fixture, because a change of
        either would make the built vectors unfit."""
        name = self.cols[0] + "-vectors"
        self.apply(
            "providers",
            "ProviderConfig",
            {
                "provider": "openai-compatible",
                "endpoint": endpoint,
                "models": {"embed": [EMBED], "rerank": [RERANK]},
                "inference": {
                    "embedDimensions": DIMENSIONS,
                    "maxBatch": 32,
                    "maxRequestBytes": 65536,
                    "maxAttempts": 2,
                    "allowTestBackend": True,
                },
                "budgets": {"dailyTotalTokens": VECTOR_TOKENS},
            },
            name,
        )
        probe = self.call(self.manager, f"/v1/providers/{name}/inference-probe", {})
        require(
            probe.get("passed") is True and probe.get("embed_dimensions") == DIMENSIONS,
            "vectors",
        )
        return name

    def identities(self):
        """The ID of each collection of the tenant by its name."""
        listed = self.call(self.rw, "/v1/collections")["collections"]
        return {row["name"]: row["id"] for row in listed}

    def ident(self, col):
        """The ID of a collection, asked for once. The address of an original
        takes the ID and not the name."""
        if col not in self.idents:
            self.idents.update(self.identities())
        return self.idents[col]

    def rollout(self, ident):
        """What the selector says of a collection, or None where nothing was
        chosen for it, which leaves it on PostgreSQL."""
        try:
            return self.call(self.rw, "/v1/retrieval-rollout/collection/" + ident)
        except Problem as e:
            if e.status != 404:
                raise
            return None

    def build_job(self, body):
        """Queue one build of index parts, for a builder of the installation."""
        return self.call(self.rw, "/v1/index-build-jobs", body)

    def job_state(self, job):
        """The job as it is now."""
        if job["state"] not in ("pending", "running"):
            return job
        return self.call(self.rw, "/v1/index-build-jobs/" + job["job_id"])

    # Seconds between two times of asking, and for how long.
    recheck, patience_open = 5, 900

    def once_open(self, ask):
        """Do `ask` again while the Server says that an index it needs is not
        open yet."""
        limit = clock() + self.patience_open
        while True:
            try:
                return ask()
            except Problem as e:
                said = str(e.detail)
                if e.status != 400 or not any(w in said for w in NOT_OPEN):
                    raise
                if clock() >= limit:
                    raise
            time.sleep(self.recheck)

    def promoted(self, index):
        """Put the built parts of one index version into the serving place,
        where a build has left them in the staged one."""
        path = "/v1/index-artifacts/" + index
        bound = {b["slot"]: b for b in self.call(self.rw, path).get("bindings", [])}
        if "staged" not in bound:
            require("serving" in bound, "parts")
            return
        request = {
            "expected_staged_generation": bound["staged"]["generation"],
            "expected_serving_generation": bound.get("serving", {}).get(
                "generation", 0
            ),
            "reason": PARTS_REASON,
        }
        self.once_open(lambda: self.call(self.rw, path + "/promote", request))

    def switch_to_parts(self, col, ident, current):
        """Serve one collection whose parts are built from them. Every version
        that may still be asked for needs its parts in the serving place; a
        refusal names those that lack them."""
        body = {"collection": col, "query": QUERY, "top_k": 1}
        request = {
            "scope_kind": "collection",
            "scope_id": ident,
            "serving": "postgres",
            "prewarm_staged": True,
            "reason": PARTS_REASON,
        }
        if current:
            request["expected_generation"] = current["generation"]
        # Search Servers open a staged index only of a collection that is
        # prewarmed or served from parts.
        current = self.call(self.rw, "/v1/retrieval-rollout", request, method="PUT")
        self.promoted(self.call(self.rw, SEARCH, body)["envelope"]["index_version"])
        request.update(
            serving="datastore",
            prewarm_staged=False,
            expected_generation=current["generation"],
        )
        promoted = set()
        while True:
            try:
                self.call(self.rw, "/v1/retrieval-rollout", request, method="PUT")
                return
            except Problem as e:
                lack = re.findall(r"(idx-[0-9a-f]+): no serving binding", str(e.detail))
                if e.status != 400 or not set(lack) - promoted:
                    raise
            for index in set(lack) - promoted:
                self.promoted(index)
                promoted.add(index)

    def built_in_parts(self, index):
        """Build the parts of one index version that is not in use yet, and put
        them into the serving place, so that it can be put into use."""
        job = self.build_job({"kind": "rebuild", "index_version_id": index})
        limit = clock() + 3600
        while job["state"] in ("pending", "running"):
            require(clock() < limit, "parts")
            time.sleep(2)
            job = self.job_state(job)
        require(job["state"] == "succeeded", "parts")
        self.promoted(index)

    def bound(self, col):
        """What the Server says of the learned vectors of a collection."""
        return self.call(self.manager, f"/v1/collections/{col}/inference")

    def embed(self, col, drain=None, least=None):
        """One build of the learned vectors of a collection, in a job of the
        Server, and its result. Every passage of the collection gets its
        vector from the stand-in, in a new index beside the one in use."""
        start = clock()
        held = self.bound(col)
        job = self.call(
            self.rw,
            "/v1/index-build-jobs",
            {"kind": "semantic", "collection_id": held["collection_id"]},
        )
        path = "/v1/index-build-jobs/" + job["job_id"]
        # A request for 32 passages a time; far more time than that takes.
        limit = start + 600 + self.counts[col]
        while job["state"] in ("pending", "running"):
            require(clock() < limit, "vectors")
            time.sleep(2)
            job = self.call(self.rw, path)
            if drain:
                drain()
        result = job.get("result") or {}
        require(
            job["state"] == "succeeded"
            and result.get("complete") is True
            and result.get("chunks") == result.get("vectors")
            and result["chunks"] >= (self.counts[col] if least is None else least),
            "vectors",
        )
        return {
            "index": result["index_version_id"],
            "chunks": result["chunks"],
            "ms": (clock() - start) * 1000,
        }

    def enroll(self, col, index, least=None):
        """Put the built vectors of a collection into use and see that they
        are: the index in use is the built one and covers every passage."""
        path = f"/v1/collections/{col}/inference"
        held = self.bound(col)
        if held["state"] == "enrolled":
            # The Server puts a newer index into use only from the earlier
            # one without learned vectors.
            back = {"expected_revision": held["revision"]}
            held = self.once_open(
                lambda: self.call(self.manager, path + "/rollback", back)
            )
        use = {"expected_revision": held["revision"]}
        held = self.once_open(lambda: self.call(self.manager, path + "/enroll", use))
        self.taught(col, held, index, least)

    def taught(self, col, held, index=None, least=None):
        require(
            held["state"] == "enrolled"
            and held.get("semantic_index_id")
            and held["semantic_index_id"] == held.get("active_index_id")
            and index in (None, held["semantic_index_id"])
            and held.get("semantic_chunks") == held.get("semantic_vectors")
            and held["semantic_chunks"]
            >= (self.counts[col] if least is None else least),
            "vectors",
        )
        self.indexes[col] = held["semantic_index_id"]
        # The index without learned vectors, which a rollback restores.
        self.priors[col] = held.get("prior_index_id")

    def learn(self, col, provider, drain=None):
        """Learned vectors for one collection of the fixture: name their
        source, build them and put them into use."""
        self.call(
            self.manager,
            f"/v1/collections/{col}/inference",
            {
                "expected_revision": 0,
                "provider_config": provider,
                "embedding": {"model": EMBED},
                "rerank": {"model": RERANK, "max_candidates": 20},
                "timeout_ms": 5000,
            },
            method="PUT",
        )
        built = self.embed(col, drain)
        self.enroll(col, built["index"])
        return built

    def reader(self, uid, life):
        """A token of a user who may read what every user may read."""
        grant = self.call(
            self.manager,
            "/v1/access-tokens",
            {"uid": uid, "access_level": 0, "scopes": ["query"], "ttl_secs": life},
        )
        return grant["token"], uid, self.rw[2]

    def configure(self, endpoint, *, completion=None, retrieval=None, chunk_chars=256):
        name = self.cols[0]
        apply = self.apply
        self.provider(endpoint)
        apply(
            "shapes",
            "Shape",
            {
                "chunking": {"strategy": "para@1", "max_chars": chunk_chars},
                "indexing": {"rrf_k": 60, "candidate_n": 50},
            },
        )
        for group in self.groups:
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
                                "mediaTypes": [DOCX if self.kb else "text/plain"],
                            },
                        }
                        for c in group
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
                group[0],
            )

    def ingest(self, col, n):
        data = document(self.seed, n, self.kb)
        path = self.path(col, n)
        digest = sha(data)
        encoded = base64.b64encode(data).decode()

        def left():
            with self.guard:
                self.sent[0] += len(data)
                self.sent[1] += len(encoded)

        if col in self.learned:
            with self.guard:
                self.pending[path] = digest
        result = self.call(
            self.rw,
            "/v1/ingest",
            {
                "filename": path,
                "media_type": DOCX if self.kb else "text/plain",
                "content_base64": encoded,
                "sha256": digest,
            },
            sent=left,
        )
        require(
            result.get("bound_to") == [col]
            and result.get("sha256") == digest
            and result.get("source_id")
            and not result.get("error"),
            "ingest",
        )
        with self.guard:
            self.sources[path] = (result["source_id"], digest)
            self.pending.pop(path, None)
            self.counts[col] += 10
            self.sent[2] += len(data)
        return digest

    def build(self, window):
        for group in self.groups:
            self.run(group, window)

    def run(self, group, window):
        """One run of a runbook, with every cutover approved."""
        window.append(clock())
        run = self.call(self.rw, f"/v1/runbooks/{group[0]}@1/runs", {}, timeout=3600)
        window.append(clock())
        path = "/v1/runs/" + run["run_id"]
        remaining = set(group)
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

    def cited(self, result, group=None):
        """The citations of a turn. It searched the collections of its
        runbook that all users may read, and no other."""
        allowed = set(self.cols[:-1] if group is None else self.groups[group])
        allowed.discard(self.cols[-1])
        require(
            set(result["collections_searched"]) == allowed and not result["skipped"],
            "user",
        )
        envs = {e["collection"]: e["envelope"] for e in result["envelopes"]}
        require(set(envs) == allowed and result["hits"], "provenance")
        cites = []
        for hit in result["hits"]:
            col = hit["collection"]
            require(col in allowed, "user")
            self.verify([hit], envs[col], col, cites)
        return cites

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
        self.cited(result)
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


# The stand-in's models for learned vectors and for reranking, and the number
# of values of a vector, which is the one of Lens.
EMBED, RERANK, DIMENSIONS = "orchard-embed", "orchard-rerank", 768
# Tokens of a day that a tenant may spend at the stand-in. The Server asks
# for a limit; this one no run reaches.
VECTOR_TOKENS = 10**12
STAND_IN = "stand-in of the runner, no model"
# What a fixture says of its learned vectors.
VECTORS = (
    "source",
    "endpoint",
    "dimensions",
    "collections",
    "passages",
    "build_ms",
    "spaces",
)


@functools.cache
def units():
    """Every value that a vector of the stand-in can hold, as JSON text."""
    return [f"{(n - 32768) / 32768:.6f}" for n in range(65536)]


# From this many passages of a collection with learned vectors, a Server built
# with its defaults gives it the approximate index (the default of
# MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD).
GRAPH_FROM = 500_000
# The topics of the stand-in's vectors for such collections.
TOPICS = 1024


def topics_of(case):
    """How many topics the stand-in's vectors have for a case: none, which
    makes random directions, unless a collection with learned vectors gets
    the approximate index. That index finds little among random directions,
    which no embedding of text is."""
    passages = case.get("vector_documents", 0) * 10
    if case.get("vectors_in_largest"):
        passages = max(passages, case.get("largest_collection", 0))
    return TOPICS if passages >= GRAPH_FROM else 0


def vector_kind(case):
    """What the stand-in's vectors of a run are, in every collection of it."""
    topics = topics_of(case)
    return f"{topics} topics" if topics else "random directions"


def values_of(raw):
    """The values of a digest of two bytes for each, as JSON text."""
    return map(units().__getitem__, memoryview(raw).cast("H"))


@functools.cache
def centre(topic):
    """The direction of one topic."""
    raw = hashlib.shake_256(b"topic %d" % topic).digest(2 * DIMENSIONS)
    return tuple(values_of(raw))


def learned_vector(text, topics=0):
    """The stand-in's vector of a text, as JSON text: the same for the same
    text, with the number of values of a real one. It says nothing about
    the meaning of the text. With topics, the digest of the text picks one,
    and the vector is the direction of that topic with every fourth value
    the text's own: passages of a topic lie near each other."""
    raw = hashlib.shake_256(text.encode()).digest(2 * DIMENSIONS)
    values = values_of(raw)
    if topics:
        near = list(centre(int.from_bytes(raw[-4:], "big") % topics))
        near[3::4] = list(values)[3::4]
        values = near
    return "[" + ",".join(values) + "]"


def relevance(query, text):
    """The stand-in's score of a passage for a query, from 0 to 1: the same
    for the same pair."""
    return int(sha((query + "\n" + text).encode())[:13], 16) / 16**13


def tokens(texts):
    return sum(len(text) // 4 + 1 for text in texts)


@contextlib.contextmanager
def stand_in(address=("127.0.0.1", 0), topics=0):
    """The stand-in for the models of a run, at one address.

    It answers the completions of the turns, and for the collections with
    learned vectors the three routes of an inference endpoint: the list of
    its models, vectors for texts and scores for passages. No model is
    behind any of them. A run with it measures the Server and the database
    and neither the answers nor the time of a model. It keeps the time
    that each of its answers took, apart for each route.
    """

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def answer(self, raw, times, start):
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
            self.wfile.flush()
            times.append((clock() - start) * 1000)

        def do_GET(self):
            if self.path != "/v1/models":
                self.send_error(404)
                return
            shared = {"object": "model", "owned_by": "capacity", "backend": "stand-in"}
            models = [
                dict(shared, id=EMBED, stage="embedding", dimensions=DIMENSIONS),
                dict(shared, id=RERANK, stage="reranking"),
            ]
            for model in models:
                # What it is: no model for retrieval.
                model["retrieval_model"] = False
            self.answer(canonical({"object": "list", "data": models}), [], clock())

        def do_POST(self):
            start = clock()
            size = int(self.headers.get("Content-Length", 0))
            routes = {
                "/api/chat": self.chat,
                "/v1/embeddings": self.embeddings,
                "/v1/rerank": self.rerank,
            }
            if self.path not in routes or not 0 < size < 1000000:
                self.send_error(400)
                return
            try:
                routes[self.path](json.loads(self.rfile.read(size)), start)
            except (ValueError, LookupError, TypeError, AttributeError):
                self.send_error(400)

        def chat(self, request, start):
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
            self.answer(raw, self.server.times, start)

        def embeddings(self, request, start):
            texts = request["input"]
            if request["model"] != EMBED or not all(isinstance(t, str) for t in texts):
                raise ValueError
            rows = ",".join(
                f'{{"object":"embedding","index":{i},'
                f'"embedding":{learned_vector(text, topics)}}}'
                for i, text in enumerate(texts)
            )
            used = tokens(texts)
            raw = (
                f'{{"object":"list","model":"{EMBED}","data":[{rows}],'
                f'"usage":{{"prompt_tokens":{used},"total_tokens":{used}}}}}'
            ).encode()
            self.server.embedded.append(len(texts))
            self.answer(raw, self.server.embed_times, start)

        def rerank(self, request, start):
            query, texts = request["query"], request["documents"]
            if request["model"] != RERANK or not isinstance(query, str):
                raise ValueError
            used = tokens([query, *texts])
            raw = canonical(
                {
                    "model": RERANK,
                    "results": [
                        {"index": i, "relevance_score": relevance(query, text)}
                        for i, text in enumerate(texts)
                    ],
                    "usage": {"prompt_tokens": used, "total_tokens": used},
                }
            )
            self.server.reranked.append(len(texts))
            self.answer(raw, self.server.rerank_times, start)

    with ThreadingHTTPServer(address, Handler) as server:
        server.answer = "Cedar " + secrets.token_hex(8)
        server.times = []
        server.prompt_sizes = []
        # The texts of each request for vectors and the passages of each
        # request for scores, and the time of each answer.
        server.embedded, server.embed_times = [], []
        server.reranked, server.rerank_times = [], []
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
    return counters_in(metric_lines(origin))


def sample(origin):
    """The counters of one Server and the name of the process that gave them,
    both from one reply."""
    lines = metric_lines(origin)
    named = (s for s in lines if s.startswith("munarium_process_info{"))
    process = next((s.rsplit(" ", 1)[0] for s in named), None)
    return counters_in(lines), process


def counters_in(lines):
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


def added(rows):
    """The counters of every Server, added up."""
    totals = dict(rows[0], signals=dict(rows[0]["signals"]))
    for row in rows[1:]:
        for name, value in row.items():
            if name == "signals":
                for key, sample in value.items():
                    totals[name][key] = totals[name].get(key, 0) + sample
            else:
                totals[name] += value
    return totals


def append_state(origin):
    """What one Server says of its fact reads and of its reads for the checks
    of appends. A value that it does not give is None."""
    wanted = (
        "munarium_claims_checked ",
        "munarium_gate_reads_total{",
        "munarium_process_info{",
    )
    found = dict(
        line.rsplit(" ", 1) for line in metric_lines(origin) if line.startswith(wanted)
    )
    process = next((k for k in found if k.startswith("munarium_process_info{")), None)
    try:
        checked = found.get("munarium_claims_checked")
        state = {
            "process": process,
            "claims_checked": None if checked is None else int(checked),
        }
        for read in READS:
            value = found.get(f'munarium_gate_reads_total{{read="{read}"}}')
            state[read] = None if value is None else int(value)
    except ValueError:
        raise Broken("metrics") from None
    return state


def append_checks(before, after):
    """Of one Server, for the time between two of its states."""
    if before["process"] is None or before["process"] != after["process"]:
        # What the first process counted in the windows is gone. The count of a
        # later one is of this run; without a name nothing says whose it is.
        replaced = None not in (before["process"], after["process"])
        gone = dict.fromkeys(("claims_checked", *READS))
        different = after["different"] if replaced else None
        return dict(gone, one_process=False, different=different)
    checked = (before["claims_checked"], after["claims_checked"])
    row = {
        "one_process": True,
        "claims_checked": None if None in checked else checked == (1, 1),
    }
    for read in READS:
        both = (before[read], after[read])
        row[read] = None if None in both else both[1] - both[0]
        require(row[read] is None or row[read] >= 0, "metrics")
    return row


def window_checks(before, after):
    """Of every Server, for the time between the two states taken of each. A
    process that answers for two ops addresses leaves another Server unseen."""
    rows = [append_checks(b, a) for b, a in zip(before, after)]
    for states in (before, after):
        named = [state["process"] for state in states]
        for row, process in zip(rows, named):
            if named.count(process) > 1:
                gone = ("claims_checked", "keyed", "whole", "equal")
                row.update(dict.fromkeys(gone), one_process=False)
    return rows


def not_keyed(row):
    """Why a run on this Server shows no level, or None."""
    if row["different"]:
        return NOT_KEYED["different"]
    if not row["one_process"]:
        return NOT_KEYED["process"]
    if any(row[read] is None for read in READS) or row["claims_checked"] is None:
        return NOT_KEYED["unknown"]
    if not row["claims_checked"]:
        return NOT_KEYED["unchecked"]
    if row["whole"] or row["equal"]:
        return NOT_KEYED["other"]
    if not row["keyed"]:
        return NOT_KEYED["none"]
    return None


def check_loss(before, after, replaced=False):
    """`replaced` says that another process answers than before, as a run with
    a loss may have it: what the first one counted is gone, and the one in its
    place must have counted nothing."""
    for name in ("interactions_dropped_total", "interactions_insert_failures_total"):
        require(not after[name] if replaced else before[name] == after[name], "audit")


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
        # Refusals that the Server may have given before it wrote a record,
        # and what each one was.
        self.maybe = [{} for _ in credentials]
        self.named = [{} for _ in credentials]
        # Each Server's sample of before a read back, which ends the run's
        # ordinary counting.
        self.last_samples = []
        self.lock = threading.Lock()
        self.checked = 0
        # Refusals before the audit record, by slug: those without a request
        # ID, and those with one of which the pages read showed no record.
        # `bare` counts the second group alone.
        self.early = Counter()
        self.bare = Counter()
        self.local = threading.local()
        self.connections = []

    def close(self):
        for conn in self.connections:
            conn.close()

    def call(
        self,
        actor,
        path,
        body=None,
        *,
        yaml=False,
        timeout=30,
        method=None,
        raw=False,
        more=None,
        told=None,
        sent=None,
    ):
        """One request. `raw` returns the status and the bytes of a good answer
        and the digest that the Server states for them, in place of parsed JSON.
        `more` adds headers. `told` reads from the status and the answer which
        status the audit record carries and whether there must be a record.
        `sent` is called when the whole request has been handed to the
        connection, whatever the answer will be."""
        token, uid, idx = actor
        headers = {
            "Authorization": "Bearer " + token,
            "X-Munarium-Uid": uid,
            "Content-Type": "text/yaml" if yaml else "application/json",
        }
        if body is not None and path.startswith("/v1/versions"):
            headers["Idempotency-Key"] = secrets.token_hex(16)
        headers.update(more or {})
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
            if sent:
                sent()
            response = conn.getresponse()
            status = response.status
            record = response.getheader("x-munarium-request-id")
            blob = response.read()
            data = {} if raw and status < 300 else json.loads(blob or b"{}")
        except Exception:
            conn.close()
            raise
        if status >= 300:
            if not isinstance(data, dict):
                data = {}
            slug = problem_slug(status, data, response.headers.get_content_type())
            # These exact middleware refusals precede interaction capture.
            before = (
                (status, slug) == (503, "overloaded")
                or (status, slug, path) == (401, "token-revoked", SEARCH)
                or (status, slug, data.get("quota"))
                == (429, "quota-exceeded", "requests_per_minute")
            )
            if not record and before:
                with self.lock:
                    self.early[slug] += 1
                raise Problem(status, slug)
        else:
            before = False
        # A Server that puts a request ID on every answer puts one on these
        # refusals too. The same status and slug can also come from a handler,
        # after the record was begun, so the record is compared if there is one.
        seen, sure, name = told(status, data) if told else (status, not before, None)
        name = str(name or (status >= 300 and slug) or status)
        if path.startswith(("/v1", "/mcp")) and not path.startswith(
            "/v1/reports/audit"
        ):
            with self.lock:
                require(
                    record
                    and record not in self.pending[idx]
                    and record not in self.maybe[idx],
                    "audit",
                )
                (self.pending if sure else self.maybe)[idx][record] = (uid, seen)
                if not sure:
                    self.named[idx][record] = name
            trace = getattr(self.local, "trace", None)
            if trace is not None:
                trace.append((idx, record))
        if status >= 300:
            if path == SEARCH and (status, slug) == (429, "quota-exceeded"):
                require(data.get("quota") == "requests_per_minute", "quota kind")
            raise Problem(status, slug, data.get("detail", ""))
        if raw:
            return status, blob, response.getheader("x-content-sha256")
        return data

    def drain(self, manager, wait=10, lost=None, deep=False):
        """Compare the records of one tenant's requests. Returns the refusals
        that no page showed a record of, and counts them: only now, after the
        pages were read, is such a refusal one before the record."""
        expected, maybe = self.pending[manager[2]], self.maybe[manager[2]]
        named = self.named[manager[2]]
        bare = dict(maybe)
        found = audit(
            self.call, manager, expected, wait, lost=lost, maybe=bare, deep=deep
        )
        self.checked += found - len(lost or ()) + len(maybe) - len(bare)
        with self.lock:
            for key in bare:
                self.early[named[key]] += 1
                self.bare[named[key]] += 1
        expected.clear()
        maybe.clear()
        named.clear()
        return set(bare)


class Level:
    """The requests of a level's mix, one method for each kind that is sent."""

    # Seconds an audit record may lag behind its answer before it counts as lost.
    patience = 30
    # Acknowledged facts remembered for each lineage, the newest by sequence.
    tail = 1000

    def __init__(self, case, tenants, fixture, client):
        self.case = case
        self.tenants = tenants
        self.fixture = fixture
        self.client = client
        self.lock = threading.Lock()
        self.free = threading.Condition(self.lock)
        self.proof = {}
        self.phase = "fixture"
        self.lineages = [[] for _ in tenants]
        self.books = [[] for _ in tenants]
        self.slots = [{} for _ in tenants]
        self.recent = [deque(maxlen=7) for _ in tenants]
        self.opened = [set() for _ in tenants]
        self.order = {k: [itertools.count() for _ in tenants] for k in KINDS}
        self.numbers = itertools.count(case["documents"])
        # The documents of each collection as the windows find them, which are
        # the ones that their words may name.
        self.held = []
        # Before the keys of this run's appends, so that a later run on the
        # same fixture writes other keys.
        self.mark = ""
        # Of a run with a loss: every append and document of the windows.
        self.wrote = None
        # Bytes of the originals that were opened and had their digest.
        self.read = 0
        # A read takes the session started about five seconds of starts before,
        # so that it is open. Turns go to the seven newest open sessions. A
        # session is closed after eight newer ones and 30 more seconds of starts.
        cycles = case["mix"]["session"] * case["peak_factor"] / 3000
        self.behind = max(1, math.ceil(cycles * 5))
        self.lag = self.behind + 8 + math.ceil(cycles * 30)

    def hold(self):
        """Note the documents that the words of the windows may name: those
        of the build. A later upload, of this run or an earlier one on the same
        fixture, has a number above them and may be in no index version."""
        self.held = []
        for t in self.tenants:
            numbers = {col: [] for col in t.cols}
            for path in sorted(t.sources):
                col, name = path.rsplit("/", 1)
                number = int(name.split(".")[0])
                if number < self.case["documents"]:
                    numbers[col].append(number)
            self.held.append(numbers)

    def find_named(self):
        """Before the windows, ask every public collection without learned
        vectors for the folio and route of one of its documents. Only that
        document holds them, so it must be among the hits: an answer that takes
        no note of the words ends the run. The windows do not check this, as
        learned vectors and scores may rank other passages first."""
        for i, t in enumerate(self.tenants):
            actor = t.reader(t.readers[0][1], 3600)
            for col in t.cols[:-1]:
                if col in t.learned:
                    continue
                number = self.held[i][col][0]
                query = words(t.seed, number).removeprefix("folio ")
                body = {"collection": col, "query": query, "top_k": 4}
                hits = t.call(actor, SEARCH, body).get("hits", [])
                named = t.path(col, number)
                require(any(h.get("source_path") == named for h in hits), "answer")
            self.client.drain(t.manager)

    def all_from_parts(self):
        """Before the windows of an installation that serves from index parts,
        ask every public collection once: each reply must say that the parts
        answered it. Returns the number of collections asked."""
        asked = 0
        for i, t in enumerate(self.tenants):
            actor = t.reader(t.readers[0][1], 3600)
            for col in t.cols[:-1]:
                number = self.held[i][col][0]
                t.search(actor, col, query=words(t.seed, number))
                asked += 1
            self.client.drain(t.manager)
        return asked

    def words_of(self, kind, i, n, cols):
        """The words of the nth request of a kind of tenant `i`, which searches
        `cols`. The seed of the case fixes them: each block of requests holds
        the kinds of words in the shares of the case, in an order of its own."""
        if self.case.get("queries") == "common":
            self.client.local.words = "every"
            return QUERY
        mix = self.case["query_mix"]
        unit = math.gcd(*mix.values())
        block = [k for k in WORD_KINDS for _ in range(mix[k] // unit)]
        name = f"{self.case['seed']}/{kind}/{i}"
        random.Random(f"{name}/{n // len(block)}").shuffle(block)
        which = self.client.local.words = block[n % len(block)]
        draw = random.Random(f"{name}/one/{n}")
        number = draw.choice(self.held[i][draw.choice(cols)])
        full = words(self.tenants[i].seed, number)
        rare = full.removeprefix("folio ")
        if which == "common":
            return full
        return rare if which == "rare" else f"{draw.randrange(10)} {rare}"

    def place(self, j):
        """The hot tenant gets its share, spread evenly; the others take turns."""
        share = self.case["hot_tenant_percent"]
        if share is None:
            return j % len(self.tenants)
        others = len(self.tenants) - 1
        hot = (j + 1) * share // 100
        if not others or hot > j * share // 100:
            return 0
        return 1 + (j - hot) % others

    def fill(self, data):
        """Lineages and their facts, the largest first and on the hot tenant.

        A lineage has one writer, which appends its facts one after the other.
        With several generators the lineages are divided among as many
        processes. Whatever their number, this process then reads the newest
        50 facts of every lineage and compares them with what its writer was
        told: they must be exactly the newest acknowledged ones, none missing
        and none added, and no two lineages may be the same. What that
        reading showed is what the run knows of a lineage when its windows
        begin.
        """
        case = self.case
        sizes = lineage_sizes(case)
        count = case.get("generators", 1)
        start = clock()
        data["facts_loaded"] = 0
        note = data.setdefault("fixture", {})
        note.update(largest_lineage=max(sizes), writers=count)
        proofs = {}
        if count > 1:

            def take(kind, done, *rest):
                data["facts_loaded"] += done
                if kind == "lineage":
                    n, lineage, proof = rest
                    require(n not in proofs and proof["id"] == lineage, "facts")
                    proofs[n] = proof

            side_by_side(self.client, self.tenants, case, "facts", count, take, note)
        for n, size in enumerate(sizes if count == 1 else ()):
            t = self.tenants[n % len(self.tenants)]
            lineage = t.call(t.rw, "/v1/versions", {})["version_id"]
            book = self.book()
            for key in range(size):
                self.fact(t, lineage, f"k{key}", book, ordered=True)
                data["facts_loaded"] += 1
                if len(self.client.pending[t.rw[2]]) >= 500:
                    self.client.drain(t.manager)
            proofs[n] = Built.proof(lineage, book)
        require(data["facts_loaded"] == case["facts"], "facts")
        require(len({p["id"] for p in proofs.values()}) == len(sizes), "facts")
        for n, size in enumerate(sizes):
            i = n % len(self.tenants)
            t, proof = self.tenants[i], proofs.get(n)
            require(proof and proof["count"] == size and not proof["open"], "facts")
            try:
                book = self.known(t, proof, exact=True)
            except Broken:
                raise Broken("facts") from None
            self.lineages[i].append(proof["id"])
            self.books[i].append(book)
            if len(self.client.pending[t.rw[2]]) >= 500:
                self.client.drain(t.manager)
        for t in self.tenants:
            self.client.drain(t.manager)
        data["fact_load_ms"] = (clock() - start) * 1000

    def adopt(self, store, data):
        """The lineages of a fixture that an earlier run built, with the books
        that `reuse` made of them. Nothing is written."""
        built = store.saved["built"]
        data["facts_loaded"] = built["facts_loaded"]
        data.setdefault("fixture", {}).update(
            largest_lineage=built["largest_lineage"],
            writers=built["writers"],
            facts_read_again=sum(len(b["order"]) for row in store.books for b in row),
        )
        for i, held in enumerate(store.saved["tenants"]):
            self.lineages[i] = [proof["id"] for proof in held["lineages"]]
            self.books[i] = store.books[i]

    @staticmethod
    def known(t, proof, exact=False):
        """The book of a lineage that earlier runs wrote.

        The file holds what the replies to their appends showed: how many
        facts the lineage had at least, the highest acknowledged sequence
        number, the newest acknowledged facts and the keys whose write got no
        reply. The newest 50 facts are read once and must agree with that. The
        answer has as many facts as were known, up to 50, and reaches the
        highest acknowledged one. A fact that the file holds has its key, and
        none of them is left out between the first row and the last. Any other
        fact lies above the highest acknowledged one, where a run that ended
        early left it, or has a key whose write got no reply. Facts older than
        the answer are not read again. `exact` is for a lineage that this run
        has just built, where nothing else wrote: the answer is then the
        newest acknowledged facts and nothing else.
        """
        lineage, top, had = proof["id"], proof["top"], proof["count"]
        held = {seq: key for seq, key in proof["tail"]}
        facts = t.call(t.rw, f"/v1/versions/{lineage}/facts?limit=50")["facts"]
        require(isinstance(facts, list) and min(50, had) <= len(facts) <= 50, "fixture")
        book = Level.book()
        book["begun"] = set(proof["open"])
        seen = set()
        for row in facts:
            require(isinstance(row, dict), "fixture")
            seq, key = row.get("seq"), row.get("key")
            require(
                row.get("version_id") == lineage
                and row.get("status") == "accepted"
                and (row.get("claim_type"), row.get("subject"), row.get("value"))
                == ("fact", "orchard", "cedar")
                and type(seq) is int
                and seq > book["top"]
                and isinstance(key, str)
                and key not in seen
                and (
                    held[seq] == key
                    if seq in held
                    else seq > top or key in book["begun"]
                ),
                "fixture",
            )
            seen.add(key)
            book["begun"].discard(key)
            book["keys"][seq] = key
            book["order"].append(seq)
            book["top"] = seq
        # Fewer than 50 rows are the whole lineage.
        first = book["order"][0] if len(facts) == 50 else 0
        require(
            book["top"] >= top
            and all(seq in book["keys"] for seq in held if seq >= first),
            "fixture",
        )
        book["count"] = had + sum(seq not in held for seq in book["order"])
        require(
            not exact
            or [[seq, book["keys"][seq]] for seq in book["order"]] == proof["tail"],
            "fixture",
        )
        return book

    @staticmethod
    def book():
        """What this run wrote to one lineage: the keys under way, and for the
        newest acknowledged facts their sequence numbers and keys."""
        return {"begun": set(), "keys": {}, "order": [], "count": 0, "top": 0}

    def fact(self, t, lineage, key, book, ordered=False):
        """One append. `ordered` is for a lineage that has one writer: each
        fact then gets a higher sequence number than the one before."""
        body = {
            "claim_type": "fact",
            "subject": "orchard",
            "key": key,
            "value": "cedar",
        }
        with self.lock:
            book["begun"].add(key)
            held = None
            if self.wrote is not None and self.phase != "fixture":
                held = self.wrote["appends"].setdefault(
                    (t.rw[2], lineage),
                    {"sent": set(), "acknowledged": {}, "before": book["top"]},
                )
                held["sent"].add(key)
        row = t.call(t.rw, f"/v1/versions/{lineage}/claims", body)["claim"]
        seq = row.get("seq")
        require(
            row["status"] == "accepted"
            and row.get("version_id") == lineage
            and type(seq) is int
            and all(row[k] == v for k, v in body.items()),
            "history",
        )
        with self.lock:
            require(seq not in book["keys"], "history")
            require(not ordered or seq > book["top"], "history")
            book["begun"].discard(key)
            book["keys"][seq] = key
            if held is not None:
                held["acknowledged"][seq] = key
            bisect.insort(book["order"], seq)
            book["count"] += 1
            book["top"] = max(book["top"], seq)
            if len(book["order"]) > 2 * self.tail:
                for old in book["order"][: -self.tail]:
                    del book["keys"][old]
                del book["order"][: -self.tail]

    def open(self):
        """Fresh user tokens for the run, the sessions that the first closes need
        and a first citation."""
        case = self.case
        # The searches for citations take as long as they take. They come
        # first and renew their own token, so that nothing which expires is
        # made before them.
        for i, t in enumerate(self.tenants):
            self.gather(t, i)
            self.client.drain(t.manager)
        life = 600 + 2 * (case["seconds"] + case["peak_seconds"])
        for i, t in enumerate(self.tenants):
            for n, (_, uid, idx) in enumerate(t.readers):
                grant = t.call(
                    t.manager,
                    "/v1/access-tokens",
                    {
                        "uid": uid,
                        "access_level": 0,
                        "scopes": ["query"],
                        "ttl_secs": life,
                    },
                )
                t.readers[n] = (grant["token"], uid, idx)
            if case["mix"]["code_mode"]:
                self.seal(t, i, life)
            for cycle in range(-self.lag, 0):
                self.start(t, i, cycle)
            self.client.drain(t.manager)

    def gather(self, t, i):
        """Citations for the originals of the run, before the windows and
        outside their counts.

        A window that opened the few documents which the one query of the mix
        finds would read them from caches. So there is one search for each
        original that the tenant is planned to open, each with the words of
        another document, spread over every collection that all users may
        read, as far as the tenant has documents.
        """
        want = sum(
            self.place(j) == i
            for phase in ("sustained", "peak")
            for j in range(planned(self.case, phase)[0]["original"])
        )
        if not want:
            return
        private = t.cols[-1] + "/"
        paths = sorted(p for p in t.sources if not p.startswith(private))
        born = None
        for path in paths[:: max(1, len(paths) // want)][:want]:
            if born is None or clock() - born > 1800:
                actor, born = t.reader(t.readers[0][1], 3600), clock()
            col, name = path.split("/")
            n = int(name.split(".")[0])
            t.search(actor, col, query=words(t.seed, n))
            if len(self.client.pending[t.manager[2]]) >= 500:
                self.client.drain(t.manager)

    def seal(self, t, i, life):
        """The table of a tenant's Code Mode runs and the token that may run on it.

        Code Mode is a choice of the installation and of each tenant: a worker,
        the set `evidence` and the tenant's switch. Where the first call says
        that one of them is missing, the runs of this tenant do not start and
        the receipt says so. Any other failure of that call ends the run.
        """
        if not t.name:
            t.table = "the tenant's name was not given"
            return
        data, ready = table(t.seed, i)
        digest = "sha256:" + sha(data)
        column = {"type": "string", "nullable": False}
        manifest = {
            "contract_version": "0.1.0",
            "canon": "canon@1",
            "tenant": t.name,
            "kind": "table",
            "logical_result_hash": digest,
            "artifact_hash": digest,
            "bytes_len": len(data),
            "media_type": "text/csv; charset=utf-8",
            "source": {
                "source_id": "fiction",
                "source_version": 1,
                "adapter": "postgres",
            },
            "versions": {"policy": "capacity@1"},
            "schema": {
                "columns": [
                    dict(column, id="c1", name="station", key=True),
                    dict(column, id="c2", name="state"),
                ]
            },
            "identity": {"row_id_rule": "keys", "rows": TABLE_ROWS},
            "completeness": {"truncated": False},
            "snapshot_vector": [
                {"source_id": "fiction", "replay_level": "sealed_result"}
            ],
            "execution": {
                "started_at": "2026-11-20T10:00:00Z",
                "ended_at": "2026-11-20T10:00:01Z",
            },
            "authorization_class": {"access_level": 0, "compartments": []},
        }
        sealed = t.call(
            t.rw,
            "/v1/evidence",
            {"manifest": manifest, "bytes_base64": base64.b64encode(data).decode()},
        )
        require(
            sealed.get("state") == "committed" and sealed.get("evidence_id"), "evidence"
        )
        uid = t.rw[1] + "-compute"
        grant = t.call(
            t.manager,
            "/v1/access-tokens",
            {
                "uid": uid,
                "access_level": 0,
                "scopes": ["mcp", "evidence_read", "evidence_code"],
                "mcp_sets": ["evidence"],
                "ttl_secs": life,
            },
        )
        t.table = (sealed["evidence_id"], digest, ready, (grant["token"], uid, i))
        try:
            seen = self.compute(t, "describe")
        except Problem as e:
            if (e.status, e.slug) not in OFF:
                raise
            t.table = "Code Mode is not offered to the tenant"
            return
        require(seen.get("artifact_hash") == digest, "evidence")

    def compute(self, t, mode, **fields):
        """One call of `compute_evidence`. A refusal that the tool returns is
        raised like the same refusal of a native route."""
        evidence, _, _, actor = t.table
        call = {
            "jsonrpc": "2.0",
            "id": RPC,
            "method": "tools/call",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": MCP[
                        "MCP-Protocol-Version"
                    ],
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
                "name": MCP["Mcp-Name"],
                "arguments": {"mode": mode, "evidence_id": evidence, **fields},
            },
        }
        reply = t.call(actor, COMPUTE, call, timeout=60, more=MCP, told=tool_record)
        content, status, slug = tool_reply(reply)
        if slug:
            raise Problem(status, slug)
        return content

    def close(self):
        for i, t in enumerate(self.tenants):
            for slot in list(self.slots[i].values()):
                if slot["id"]:
                    path = f"/v1/sessions/{slot['id']}/close"
                    self.same(t.call(slot["actor"], path, {}), slot, "closed")
            self.slots[i].clear()

    def slot(self, i, cycle):
        with self.lock:
            return self.slots[i].setdefault(
                cycle,
                {
                    "ready": threading.Event(),
                    "id": None,
                    "actor": None,
                    "users": 0,
                    "closing": False,
                    # The runbook of the session, one after the other.
                    "group": cycle % len(self.tenants[i].groups),
                },
            )

    @staticmethod
    def same(reply, slot, state):
        """A reply about a session names that session, its user and its state."""
        require(
            reply.get("session_id") == slot["id"]
            and reply.get("uid") == slot["actor"][1]
            and reply.get("state") == state,
            "session",
        )

    def start(self, t, i, cycle):
        slot = self.slot(i, cycle)
        actor = t.readers[cycle % len(t.readers)]
        try:
            path = f"/v1/runbooks/{t.groups[slot['group']][0]}@1/sessions"
            made = t.call(actor, path, {})["session_id"]
            require(isinstance(made, str) and made, "session")
            with self.lock:
                slot.update(id=made, actor=actor)
                self.recent[i].append(slot)
        finally:
            slot["ready"].set()

    def take(self, kind, i, n, latest):
        """The session a request depends on. Waiting for it ends at `latest`.

        A turn takes one of the newest open sessions and holds it until its
        answer. A read takes an earlier session and holds it as well. A close
        first takes its session out of the choice of later turns, then waits
        until nothing holds it.
        """
        if kind in ("turn_answer", "turn_retrieval"):
            with self.lock:
                live = [s for s in self.recent[i] if not s["closing"]]
                if not live:
                    raise Unstarted("no session is open")
                slot = live[n % len(live)]
                slot["users"] += 1
            return slot, True
        if kind == "original" and not self.tenants[i].cites:
            raise Unstarted("no original is cited")
        if kind == "code_mode" and isinstance(self.tenants[i].table, str):
            raise Unstarted(self.tenants[i].table)
        cycle, step = divmod(n, 3)
        if kind != "session" or not step:
            return None, False
        slot = self.slot(i, cycle - (self.behind if step == 1 else self.lag))
        if step == 2:
            with self.lock:
                slot["closing"] = True
        ready = slot["ready"].wait(max(0, latest - clock()))
        with self.free:
            if not ready or not slot["id"] or step == 1 and slot["closing"]:
                if ready and step == 2:
                    self.slots[i].pop(cycle - self.lag, None)
                raise Unstarted("the session is not open")
            if step == 1:
                slot["users"] += 1
            elif not self.free.wait_for(
                lambda: not slot["users"], max(0, latest - clock())
            ):
                raise Unstarted("the session is in use")
        return slot, step == 1

    def release(self, held):
        slot, used = held
        if used:
            with self.free:
                slot["users"] -= 1
                self.free.notify_all()

    def session(self, t, i, n, held):
        """Start, read and close in turn. Each reply names its session and state."""
        cycle, step = divmod(n, 3)
        if step == 0:
            return self.start(t, i, cycle)
        slot = held[0]
        path = f"/v1/sessions/{slot['id']}"
        if step == 1:
            return self.same(t.call(slot["actor"], path), slot, "open")
        try:
            self.same(t.call(slot["actor"], path + "/close", {}), slot, "closed")
        finally:
            # One close is sent for a session, whatever its outcome.
            with self.lock:
                self.slots[i].pop(cycle - self.lag, None)

    def turn(self, t, slot, complete, query=QUERY):
        start = clock()
        result = t.call(
            slot["actor"],
            f"/v1/sessions/{slot['id']}/turns",
            {"query": query, "complete": complete},
        )
        elapsed = (clock() - start) * 1000
        number = result.get("ordinal")
        require(
            result.get("session_id") == slot["id"]
            and type(number) is int
            and number > 0,
            "session",
        )
        cites = t.cited(result, slot["group"])
        stages = (result.get("execution") or {}).get("stages", [])
        envs = {
            e.get("collection"): e.get("envelope") or {}
            for e in result.get("envelopes") or []
        }
        self.used(t.staged(t.groups[slot["group"]], stages, envs=envs, sent=start))
        reply = result.get("completion")
        if complete:
            require(
                reply["text"] == self.fixture.answer and reply["model"] == "orchard",
                "answer",
            )
        else:
            require(reply is None, "answer")
        # Kept for the originals only now that the whole turn has passed.
        t.keep(cites)
        return elapsed

    def turn_answer(self, t, i, n, held):
        return self.asked_turn("turn_answer", t, i, n, held[0], True)

    def turn_retrieval(self, t, i, n, held):
        return self.asked_turn("turn_retrieval", t, i, n, held[0], False)

    def asked_turn(self, kind, t, i, n, slot, complete):
        # The words name a document that the users of the turn may read.
        cols = [c for c in t.groups[slot["group"]] if c != t.cols[-1]]
        return self.turn(t, slot, complete, self.words_of(kind, i, n, cols))

    def used(self, learned):
        """Say of the request of this thread whether learned vectors
        answered it."""
        self.client.local.learned = learned

    def search(self, t, i, n, held):
        col = t.cols[n % (len(t.cols) - 1)]
        return t.search(
            t.readers[n % len(t.readers)],
            col,
            query=self.words_of("search", i, n, [col]),
            timed=True,
            mark=self.used,
        )

    def original(self, t, i, n, held):
        """A user opens an original that a search or a turn of this run cited,
        each time the next document that has a citation.

        The bytes have the digest of the document that was ingested under
        that number, and the digest that the Server states is the cited one.
        The whole original was asked for, so the answer is 200 and no other
        success.
        """
        col, version, _, source, digest = t.cites[n % len(t.cites)]
        path = (
            f"/v1.2/collections/{t.ident(col)}/originals/{source}/{digest}?"
            + urlencode({"index_version": version})
        )
        status, blob, stated = t.call(t.readers[n % len(t.readers)], path, raw=True)
        require(status == 200 and stated == digest and sha(blob) == digest, "original")
        with self.lock:
            self.opened[i].add((col, source))
            self.read += len(blob)

    def code_mode(self, t, i, n, held):
        """One run of the program over the tenant's sealed table.

        The result is the number of ready rows, derived from this table by
        this program: the reply names both by digest and counts every row.
        """
        evidence, digest, ready, _ = t.table
        got = self.compute(t, "run", artifact_hash=digest, program=PROGRAM)
        require(
            got.get("derived") is True
            and got.get("rows") == TABLE_ROWS
            and got.get("result") == ready
            and got.get("evidence_id") == evidence
            and got.get("artifact_hash") == digest
            and got.get("program_sha256") == "sha256:" + sha(PROGRAM.encode())
            and got.get("result_sha256") == "sha256:" + sha(str(ready).encode()),
            "compute",
        )

    def fact_read(self, t, i, n, held):
        """The newest 50 facts of one lineage, compared with what was written.

        Each fact names the lineage, is accepted, follows the one before it and
        has a key of its own. A fact whose write was acknowledged carries the
        key written under that sequence number; any other fact carries a key
        whose write is under way. The answer reaches at least the newest fact
        acknowledged before the read began and leaves out no acknowledged fact
        between its first row and its last. Appends that arrive during the read
        may be in it or not. A fact older than the remembered tail cannot be
        compared and fails.
        """
        at = self.lineage(i, n)
        lineage, book = self.lineages[i][at], self.books[i][at]
        with self.lock:
            had, top = book["count"], book["top"]
        path = f"/v1/versions/{lineage}/facts?limit=50"
        facts = t.call(t.rw, path)["facts"]
        require(isinstance(facts, list) and min(50, had) <= len(facts) <= 50, "facts")
        first = last = found = 0
        seen = set()
        with self.lock:
            keys, begun, order = book["keys"], book["begun"], book["order"]
            for row in facts:
                seq, key = row.get("seq"), row.get("key")
                require(
                    row.get("version_id") == lineage
                    and row.get("status") == "accepted"
                    and (row.get("claim_type"), row.get("subject"), row.get("value"))
                    == ("fact", "orchard", "cedar")
                    and type(seq) is int
                    and seq > last
                    and key not in seen
                    and (keys[seq] == key if seq in keys else key in begun),
                    "facts",
                )
                seen.add(key)
                first, last = first or seq, seq
                found += seq in keys
            due = bisect.bisect_right(order, last) - bisect.bisect_left(order, first)
            require(last >= top and (found == due or not facts), "facts")

    def lineage(self, i, n):
        """Which lineage of a tenant the n-th fact read or append goes to.

        All of them in turn; in the runs of the third variant only the first,
        which on the hot tenant is the largest, or the first 16.
        """
        return n % min(len(self.lineages[i]), self.case.get("lineage_spread", 1 << 62))

    def append(self, t, i, n, held):
        at = self.lineage(i, n)
        key = f"{self.mark}{self.phase}{n}"
        self.fact(t, self.lineages[i][at], key, self.books[i][at])

    def document(self, t, i, n, held):
        self.upload(t, t.cols[n % len(t.cols)])

    def upload(self, t, col):
        reply = {}
        with self.lock:
            number = next(self.numbers)
            if self.wrote is not None:
                self.wrote["documents"].append((t.rw[2], col, number, reply))
        digest = t.ingest(col, number)
        if self.wrote is not None:
            # Only the reply to the upload says that it was accepted.
            source = t.sources[t.path(col, number)][0]
            reply.update(source_id=source, digest=digest)

    def lists(self, t, i, n, held):
        if n % 3 == 0:
            require(t.call(t.rw, "/v1/limits")["limits"], "settings")
        elif n % 3 == 1:
            require(t.call(t.manager, "/v1/reports/scale")["db_pool"], "settings")
        else:
            grant = t.call(
                t.manager,
                "/v1/access-tokens",
                {
                    "uid": t.cols[0] + "-visitor",
                    "access_level": 0,
                    "scopes": ["query"],
                    "ttl_secs": 60,
                },
            )
            require(grant.get("token") and grant.get("jti"), "token")

    @contextlib.contextmanager
    def send(self, row, latest):
        """One scheduled request. Its request IDs tie it to its audit records."""
        i = row["tenant"]
        with self.lock:
            n = next(self.order[row["kind"]][i])
        held = self.take(row["kind"], i, n, latest)

        def go():
            self.client.local.trace = trace = []
            self.client.local.learned = False
            self.client.local.words = None
            try:
                return getattr(self, row["kind"])(self.tenants[i], i, n, held)
            finally:
                self.client.local.trace = None
                if self.client.local.learned:
                    row["learned"] = True
                if self.client.local.words:
                    row["words"] = self.client.local.words
                self.proof[row["id"]] = trace

        try:
            yield go
        finally:
            self.release(held)

    def confirm(self, rows):
        """A request counts as answered with its record only when each one is found."""
        lost, bare = set(), set()
        for t in self.tenants:
            idx = t.manager[2]
            missing = {}
            awaited = len(self.client.pending[idx]) + len(self.client.maybe[idx])
            wait = self.patience + awaited / 500
            absent = self.client.drain(t.manager, wait, missing)
            lost.update((idx, key) for key in missing)
            bare.update((idx, key) for key in absent)
        unrecorded = 0
        for row in rows:
            made = self.proof.get(row["id"], [])
            gone = any(pair in lost for pair in made)
            # A refusal whose record no page showed is not audited, and not lost.
            row["audited"] = (
                bool(made) and not gone and not any(pair in bare for pair in made)
            )
            unrecorded += gone
        return unrecorded, len(lost)


def p95(times):
    """The time that 95 of 100 took, of at least twenty."""
    times = sorted(times)
    return times[math.ceil(len(times) * 0.95) - 1] if len(times) >= 20 else None


class Renewal(threading.Thread):
    """One build of learned vectors while the sustained window runs.

    A quarter into the window the first collection with learned vectors
    gets one new document and is built again, beside the index in use: the
    Server builds a new index only for other documents than the one in use
    has, and it asks for the vector of every passage again. Then the new
    index is put into use. The Server does that from the index without
    learned vectors only, so for that moment the collection answers from
    it; those answers are counted apart.
    """

    def __init__(self, level, wait, began, store=None):
        super().__init__(daemon=True)
        self.level = level
        self.store = store
        self.tenant = next(t for t in level.tenants if t.learned)
        self.col = self.tenant.learned[0]
        # Both from the start of the window.
        self.wait = wait
        self.began = began
        self.result = None
        self.failure = None

    def run(self):
        t, col = self.tenant, self.col
        try:
            time.sleep(max(0, self.began + self.wait - clock()))
            held = t.bound(col)
            before = held["semantic_chunks"]
            self.level.upload(t, col)
            start = clock()
            built = t.embed(col, least=before + 10)
            require(built["index"] != held["semantic_index_id"], "vectors")
            # Before the new index can answer, the file names the documents
            # that a later run may get from it.
            if self.store:
                self.store.keep_added(self.level.tenants)
            parts = clock()
            if t.engines is not None:
                # Served from parts: the new index needs its own before it
                # can be put into use.
                # The records of the polls are compared after the windows:
                # the queue of records is that of the mix meanwhile.
                t.built_in_parts(built["index"])
            switch = clock()
            t.switching(col, built["index"])
            t.enroll(col, built["index"], least=before + 10)
            t.switched(col)
            end = clock()
            self.result = {
                "tenant": t.rw[2],
                "collection": t.cols.index(col),
                "passages_before": before,
                "passages": built["chunks"],
                "started_s": start - self.began,
                "build_ms": built["ms"],
                "switch_ms": (end - switch) * 1000,
                "ended_s": end - self.began,
            }
            if t.engines is not None:
                self.result["parts_ms"] = (switch - parts) * 1000
        except (
            Broken,
            Problem,
            OSError,
            http.client.HTTPException,
            ValueError,
            LookupError,
            TypeError,
        ) as e:
            self.failure = e

    def ended(self, seconds):
        """What the build did, once it has ended. A build that failed fails
        the run."""
        self.join()
        if self.failure:
            raise Broken("vectors") from self.failure
        self.result["within_the_window"] = self.result["ended_s"] <= seconds
        return self.result


def engines(tenants):
    """How many searches each engine has answered, where the replies say it."""
    total = Counter()
    for t in tenants:
        with t.guard:
            total.update(t.engines or {})
    return total


def level_scenarios(
    case, tenants, foreign, fixture, data, client, store=None, servers=(), loss=None
):
    """The mix at the sustained rate and then at the peak, with every kind counted."""
    level = Level(case, tenants, fixture, client)
    rows = data["raw"]
    data["stage"] = "facts"
    reused = bool(store and store.saved)
    if reused:
        level.adopt(store, data)
    else:
        level.fill(data)
    if store:
        if not reused:
            store.save(case, data, level)
        data["fixture"].update(store.reserve(case, level), reused=reused)
    if case.get("parts"):
        # The fixture is on the file by now: a later run takes it up here.
        data["stage"] = "parts"
        data["parts"] = serve_from_parts(client, tenants, case["parts"])
    # The address of an original takes the collection's ID. Read now, so that
    # no timed request reads them.
    for t in tenants:
        t.idents = t.identities()
    level.open()
    # Of the two windows alone: what left as documents, what the Server
    # accepted of it, the originals that were read and had their digest, and
    # the installation's count before and after. What this process counted
    # is kept whatever becomes of a reading; a reading that was not made
    # leaves its entry out.
    windows = data.setdefault("bytes", {"fixture": None})["windows"] = {}
    try:
        windows["stored_before"] = [stored(client, t) for t in tenants]
        level.hold()
        level.find_named()
        if case.get("parts"):
            data["parts"]["checked_collections"] = level.all_from_parts()
        states = [append_state(origin) for origin in servers]
        if loss:
            level.wrote = {"appends": {}, "documents": []}
            data["loss"] = {"record": None}
        for phase in ("sustained", "peak"):
            data["stage"] = level.phase = phase
            counts, seconds = planned(case, phase)
            rate = sum(counts.values()) / seconds
            workers = min(512, max(8, 3 * math.ceil(rate)))
            if loss:
                # A request to a lost machine is held until its time limit of
                # 30 seconds, and the load must not stop with it.
                workers = min(2048, max(workers, 31 * math.ceil(rate)))
            renewal = None
            answered = engines(tenants)
            began = clock()
            started = time.time()
            data["phases"][phase] = {"started_utc": utc(started)}
            if phase == "sustained" and any(t.learned for t in tenants):
                renewal = Renewal(level, seconds / 4, began, store)
                renewal.start()
            try:
                elapsed, drain = offer_mix(
                    rows,
                    phase,
                    counts,
                    seconds,
                    workers,
                    level.place,
                    level.send,
                    start=began,
                )
            finally:
                if renewal:
                    renewal.join()
            if renewal:
                try:
                    renewed = renewal.ended(seconds)
                except Broken:
                    # A build that a loss ended is said and ends no run; the
                    # level then lacks its build in the window.
                    if not loss:
                        raise
                    renewed = {"failed": str(renewal.failure)[:200]}
                    renewed["within_the_window"] = False
                data.setdefault("vectors", {})["renewed"] = renewed
            delays = sorted(
                r["delay_ms"] for r in rows if r["phase"] == phase and "delay_ms" in r
            )
            data["phases"][phase] = {
                "seconds": elapsed,
                "drain_seconds": drain,
                "workers": workers,
                "started_utc": utc(started),
                "started_s": started,
                "load_delay_p95_ms": p95(delays),
                "load_delay_max_ms": delays[-1] if delays else None,
                "every_10_s": intervals(rows, phase, seconds),
            }
            if case.get("parts"):
                data["phases"][phase]["searches_answered_by"] = dict(
                    engines(tenants) - answered
                )
        if loss:
            # Everything is compared after the repair has ended, or when no
            # record of it came in time.
            data["stage"] = "repair"
            record, times = loss_record(loss["record"], loss["wait"])
            data["loss"].update(record=record, times=times)
        windows["stored_after"] = [stored(client, t) for t in tenants]
        data["append_checks"] = window_checks(
            states, [append_state(origin) for origin in servers]
        )
    finally:
        windows.update(sent(tenants), originals_verified=level.read)
        level.close()
        if any(t.learned for t in tenants):
            # What the stand-in was asked for since the run began, the build
            # of the fixture included, and the time that its answers took.
            data.setdefault("vectors", {}).update(
                source=STAND_IN,
                kind=vector_kind(case),
                stand_in={
                    "vector_requests": len(fixture.embedded),
                    "vectors": sum(fixture.embedded),
                    "vector_p95_ms": p95(fixture.embed_times),
                    "score_requests": len(fixture.reranked),
                    "scored_passages": sum(fixture.reranked),
                    "score_p95_ms": p95(fixture.rerank_times),
                },
                answers_from_the_earlier_index=sum(t.plain for t in tenants),
                turns_without_scores=sum(t.unscored for t in tenants),
                searches_without_scores=sum(t.thin for t in tenants),
            )
    if store:
        store.record(level)
    # How many documents the run could open and how many it did open. With few
    # different ones the windows open the same originals again and again.
    data["originals"] = {
        "cited": sum(len(t.cites) for t in tenants),
        "opened": sum(len(seen) for seen in level.opened),
    }
    data["stage"] = "audit"
    unrecorded, lost = level.confirm(rows)
    data["answered_without_audit"] = unrecorded
    data["lost_audit_records"] = lost
    if loss:
        data["stage"] = level.phase = "read back"
        client.last_samples = [sample(origin) for origin in servers]
        read_back(level, data["loss"])
        data["stage"] = "audit"
    for row in rows:
        if "rule" in row:
            raise Broken(row["rule"])
    require(not lost, "audit")


def level_grade(case, data):
    """What the run shows of the level, and by name everything it does not."""
    goals = case["objectives"]
    outcomes = dict.fromkeys(goals, "not measured")
    rows = data["raw"]
    complete = data["state"] == "complete"
    missing = []
    windows = {}
    times = {name: [] for name in ("light", "search", "write")}
    rates = []
    run = case.get("variant") or ""
    alone = run.removeprefix("only-") if run.startswith("only-") else None
    for phase in ("sustained", "peak"):
        counts, seconds = planned(case, phase)
        windows[phase] = {}
        for kind in KINDS:
            mine = [r for r in rows if r["phase"] == phase and r.get("kind") == kind]
            stats = summary(mine)
            done = sum(
                r["outcome"] == "completed" and r.get("audited", False) for r in mine
            )
            waiting = sum("unavailable" in r for r in mine)
            stats.update(
                planned=counts[kind],
                succeeded=done,
                seconds=seconds,
                unavailable=waiting,
            )
            windows[phase][kind] = stats
            where = {"phase": phase, "kind": kind}
            reason = None
            if alone and kind != alone:
                reason = "not part of this run"
            elif not counts[kind]:
                reason = "the rate gives less than one request in the window"
            if reason:
                missing.append(dict(where, what="kind", reason=reason))
                continue
            rates.append(1000 * done >= goals["success_per_mille"] * counts[kind])
            if not rates[-1]:
                missing.append(
                    dict(where, what="rate", planned=counts[kind], succeeded=done)
                )
            late = stats["not_started"] - waiting
            if late:
                missing.append(dict(where, what="not started", requests=late))
            if waiting:
                missing.append(dict(where, what="unavailable", requests=waiting))
            if LIMITS[kind]:
                limit = goals[LIMITS[kind] + "_p95_ms"]
                times[LIMITS[kind]].append(stats["p95_ms"])
                if stats["p95_ms"] is None:
                    missing.append(dict(where, what="time", reason="too few samples"))
                elif stats["p95_ms"] > limit:
                    missing.append(
                        dict(where, what="time", p95_ms=stats["p95_ms"], limit_ms=limit)
                    )
    if case["divided_by"] > 1:
        missing.append(
            {
                "what": "size",
                "reason": "sizes and rates are divided",
                "by": case["divided_by"],
            }
        )
    if [case["seconds"], case["peak_seconds"]] != case["full_seconds"]:
        missing.append({"what": "duration", "reason": "a window is shortened"})
    for key in LEVEL_SHAPE:
        if case[key] != case["stated"][key]:
            missing.append(
                {
                    "what": "size",
                    "reason": "the run differs from the level",
                    "size": key,
                    "stated": case["stated"][key],
                    "run": case[key],
                }
            )
    built = data.get("fixture", {})
    for key in ("largest_collection", "largest_lineage"):
        if built.get(key) != case[key]:
            missing.append(
                {
                    "what": "size",
                    "reason": "the fixture differs from the case",
                    "size": key,
                    "stated": case[key],
                    "built": built.get(key),
                }
            )
    # A variant is several runs. One receipt holds at most one of them, so no
    # receipt reaches a variant; the run it holds is named with its variant.
    run = case.get("variant")
    mine, declared = VARIANT_RUNS.get(run, (None, None))
    for plain, v in zip(VARIANTS, variants(case["name"])):
        entry = {"what": "variant", "variant": v, "reason": "not run"}
        if plain == mine:
            entry.update(reason="one run of it", run=run)
            seen = [row["replicas"] for row in data.get("settings", [])]
            if declared is CONFIGURED and seen != [servers(case)] * case["tenants"]:
                # The setup compares the number for each tenant. A run that
                # ended before that, or at it, has not confirmed the number.
                declared = UNCHECKED
            if declared:
                entry["setting"] = declared
        missing.append(entry)
    if run:
        missing.append({"what": "run", "reason": "a variant run is not the level"})
    checks = data.get("append_checks") or []
    if not checks:
        missing.append({"what": "server", "reason": NOT_ASKED})
    for number, row in enumerate(checks, 1):
        reason = not_keyed(row)
        if reason:
            missing.append({"what": "server", "server": number, "reason": reason})
    learned = data.get("vectors") or {}
    if not case["vector_collections"]:
        missing.append({"what": "fixture", "reason": NO_VECTORS})
    elif not (learned.get("renewed") or {}).get("within_the_window"):
        missing.append({"what": "fixture", "reason": NO_RENEWAL})
    if case["vector_collections"]:
        # The requests that learned vectors answered, apart for each window.
        learned["windows"] = {
            phase: {
                kind: summary(
                    [
                        r
                        for r in rows
                        if r["phase"] == phase
                        and r.get("kind") == kind
                        and r.get("learned")
                    ]
                )
                for kind in ("search", "turn_retrieval", "turn_answer")
            }
            for phase in ("sustained", "peak")
        }
        data["vectors"] = learned
    queries = case.get("queries", "mix")
    if queries == "common":
        missing.append({"what": "queries", "reason": WORST_WORDS})
    asked = {
        "queries": queries,
        "mix_per_cent": case["query_mix"],
        "basis": "assumed",
        "windows": {},
    }
    for phase in ("sustained", "peak"):
        asked["windows"][phase] = by_kind = {}
        for kind in ("search", "turn_retrieval", "turn_answer"):
            mine = [r for r in rows if r["phase"] == phase and r.get("kind") == kind]
            by_kind[kind] = {
                word: summary([r for r in mine if r.get("words") == word])
                for word in sorted({r["words"] for r in mine if "words" in r})
            }
    if min(arranged(case).cols) - 1 < case["turn_collections"]:
        missing.append({"what": "fixture", "reason": TURN_LIMIT})
    if data.get("fixture", {}).get("reused"):
        missing.append({"what": "fixture", "reason": REUSE_LIMIT})
    broken = any("rule" in r for r in rows)
    if data.get("failure") == "audit" or data.get("answered_without_audit"):
        outcomes["lost_audit"] = "missed"
    elif complete:
        outcomes["lost_audit"] = "met"
    # One read by key that differs from the whole read is a fault in the
    # checks of an append. Of a Server whose process did not answer for the
    # whole of the windows, nothing shows that there was none.
    broken = broken or any(row["different"] or not row["one_process"] for row in checks)
    if broken:
        outcomes["failed_assertions"] = "missed"
    elif complete:
        outcomes["failed_assertions"] = "met"
    if complete:
        if rates:
            outcomes["success_per_mille"] = "met" if all(rates) else "missed"
        for name, seen in times.items():
            limit = goals[name + "_p95_ms"]
            if any(v is not None and v > limit for v in seen):
                outcomes[name + "_p95_ms"] = "missed"
            elif seen and None not in seen:
                outcomes[name + "_p95_ms"] = "met"
    else:
        missing.append({"what": "run", "reason": "the run did not complete"})
    data["level"] = {
        "name": case["name"],
        "variant": run,
        "shown": complete and not missing and "missed" not in outcomes.values(),
        "windows": windows,
        "words": asked,
        "not_reached": missing,
        "notes": [*NOTES, *([VECTOR_NOTE] if case["vector_collections"] else [])],
    }
    if "loss" in data:
        loss_verdict(case, data, missing)
    return outcomes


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
        "tool_sha256": sha(TOOL.read_bytes().replace(b"\r\n", b"\n")),
        "state": "running",
        "matrix": "not measured",
        "raw": [],
        "phases": {},
        "checks": {},
        "objectives": {},
        "started_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    data["planned_retrievals"] = (
        sum(sum(planned(case, p)[0].values()) for p in ("sustained", "peak"))
        if "mix" in case
        else (case["tenants"] - 1 + 2 * case["rps"]) * case["seconds"]
    )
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
        data["objectives"] = (level_grade if "mix" in case else grade)(case, data)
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


def installed(case, client, tenant):
    """The settings that the installation reports for one tenant. The number
    of Servers must be the one of the run."""
    limits = client.call(tenant.rw, "/v1/limits")["limits"]
    scale = client.call(tenant.manager, "/v1/reports/scale")
    used = [r.get("used") for r in limits if r["name"] == "quota.stored_bytes"]
    require(
        limits and scale["db_pool"] and scale["replica_count"] == servers(case),
        "settings",
    )
    # Said before anything of the run is ingested or built.
    beside = case.get("parts") and tenant.learned and scale.get("search_servers")
    require(not beside, SEARCH_SERVERS)
    return {
        "limits": {r["name"]: r["value"] for r in limits},
        "max_connections": scale["db_pool"]["max_connections"],
        "replicas": scale["replica_count"],
        "admission": [
            {k: r[k] for k in ("plane", "pool", "capacity")} for r in scale["admission"]
        ],
        "stored_bytes": used[0] if used and type(used[0]) is int else None,
    }


def sent(tenants):
    """The documents of the uploads that left whole, with their base64 form
    as the requests carried it, and the documents that the Server accepted."""
    names = ("documents_sent", "documents_sent_base64", "documents_accepted")
    return {name: sum(t.sent[k] for t in tenants) for k, name in enumerate(names)}


def loaded(data, client, tenants):
    """The bytes of a build, apart from those of the windows.

    Called when the fixture is built and before the run is opened, outside
    every timer: what the build sent and the Server accepted, and what the
    installation counts as stored content of each tenant before the first
    document and after the build. That count is there for a tenant with a
    limit on stored bytes, else it is null; it covers sources and evidence
    content and no index. The counters then start again for the windows.
    What this process counted and the first reading are kept before the
    second reading is made, so a reading that fails takes nothing with it
    and leaves its own entry out.
    """
    built = counted(data, tenants)
    built["stored_after"] = [stored(client, t) for t in tenants]


def counted(data, tenants):
    """What the build sent and the Server accepted so far, with the first
    reading of the installation's count. No request is made, so a build that
    failed can still say it; the second reading is then missing."""
    before = [row.get("stored_bytes") for row in data["settings"]]
    built = dict(sent(tenants), stored_before=before)
    data["bytes"] = {"fixture": built}
    for t in tenants:
        t.sent = [0, 0, 0]
    return built


def placed(case, n, places):
    """The place of document `n` in the list of all collections. A level case
    has a layout of its own."""
    if not case.get("largest_collection"):
        return n % places
    return arranged(case).place(n)


# Seconds after which a writer reports what it has, and seconds of silence
# after which the process that started it gives it up. A writer is silent
# for one request and the time between two reports at most, and the
# connection gives a request up when nothing arrives for 30 seconds. The
# records of a writer are therefore looked for that long as well.
REPORT = 5
QUIET = 120


def shipped(client):
    """The records that the requests of a writer must have or may have, taken
    out of its own lists: the process that started the writers looks them up,
    once for all of them. A refusal that needs no record carries its name.
    With them go the refusals that came before any record, by their name, as
    the writer counted them since its last report."""
    with client.lock:
        rows = [
            [idx, key, uid, status, None]
            for idx, held in enumerate(client.pending)
            for key, (uid, status) in held.items()
        ]
        rows += [
            [idx, key, uid, status, client.named[idx][key]]
            for idx, held in enumerate(client.maybe)
            for key, (uid, status) in held.items()
        ]
        early = dict(client.early)
        for held in (*client.pending, *client.maybe, *client.named, client.early):
            held.clear()
    return [rows, early]


def spent(tenants):
    """The bytes that a writer has sent and that were accepted since its last
    report, for each tenant."""
    counts = []
    for t in tenants:
        with t.guard:
            counts.append(t.sent)
            t.sent = [0, 0, 0]
    return counts


def write_documents(case, client, tenants, part, count, say):
    """The documents of one writer: every number that leaves `part` when it
    is divided by `count`. Each report carries the documents that were
    acknowledged and the bytes that were sent since the report before, also
    the last one, which is made when a request has failed."""
    placement = [(t, c) for t in tenants for c in t.cols]
    done, last = [], clock()
    try:
        for n in range(part, case["documents"], count):
            place = placed(case, n, len(placement))
            t, col = placement[place]
            digest = t.ingest(col, n)
            done.append([n, place, t.sources.pop(t.path(col, n))[0], digest])
            if len(done) == 100 or clock() - last >= REPORT:
                say(["documents", shipped(client), done, spent(tenants)])
                done, last = [], clock()
    finally:
        say(["documents", shipped(client), done, spent(tenants)])


def write_facts(case, client, tenants, part, count, say):
    """The lineages of one writer, each created and filled by it alone, so
    that the order of its facts is the order of its appends. The appends
    that were acknowledged are reported also when one fails."""
    level = Level(case, tenants, None, client)
    sizes = lineage_sizes(case)
    last = clock()
    for n in range(part, len(sizes), count):
        t = tenants[n % len(tenants)]
        book, told = level.book(), 0
        try:
            lineage = t.call(t.rw, "/v1/versions", {})["version_id"]
            for key in range(sizes[n]):
                level.fact(t, lineage, f"k{key}", book, ordered=True)
                if key + 1 - told == 500 or clock() - last >= REPORT:
                    say(["facts", shipped(client), key + 1 - told])
                    told, last = key + 1, clock()
        except Exception:
            say(["facts", shipped(client), book["count"] - told])
            raise
        require(book["count"] == sizes[n] and not book["begun"], "facts")
        proof = Built.proof(lineage, book)
        say(["lineage", shipped(client), sizes[n] - told, n, lineage, proof])


STAGES = {"documents": write_documents, "facts": write_facts}


def writer(origin, slots, layout, case, stage, part, count, pipe):
    """One writer of a build, in a process of its own.

    It sends its share of the documents or of the lineages and reports what
    the Server answered, with the records that its requests must have. It
    reads no audit report and writes no file, and it gets no credential of
    a manager. A failure is reported by its name alone, after what was
    acknowledged before it, and ends the writer.
    """
    client = Client(origin, [None] * slots)
    try:
        tenants = []
        for rw, cols in layout:
            tenant = Tenant(client.call, rw, None, cols, [], case["seed"])
            tenant.kb = case.get("document_kb")
            tenants.append(tenant)
        STAGES[stage](case, client, tenants, part, count, pipe.send)
        pipe.send(["done", shipped(client)])
    except Broken as e:
        pipe.send(["failed", shipped(client), "rule", str(e)])
    except Problem as e:
        pipe.send(["failed", shipped(client), "http", e.status])
    except (
        OSError,
        http.client.HTTPException,
        ValueError,
        KeyError,
        TypeError,
        IndexError,
        RuntimeError,
    ) as e:
        pipe.send(["failed", shipped(client), "rule", type(e).__name__])
    finally:
        client.close()
        pipe.close()


def listen(pipe, part, heard, over):
    """Read the messages of one writer, each one whole, and hand them on. A
    pipe that ends is handed on as no message. Once `over` is set nothing is
    handed on, and a message that nobody takes is not waited with."""

    def hand(item):
        while not over.is_set():
            try:
                heard.put(item, timeout=0.5)
                return True
            except queue.Full:
                pass
        return False

    try:
        while hand((part, pipe.recv())):
            pass
    except (EOFError, OSError):
        hand((part, None))


def dismiss(started, readers, pipes, over):
    """Stop the writers of a stage and end what listened to them.

    Every writer is told to stop before any of them is waited for. What
    goes wrong with one of them keeps none of the others from being
    stopped, and nothing is raised here, so a stage that failed keeps its
    own failure. The waiting is bounded. Returns how many writer processes
    and how many readers may still be running after it.
    """
    quiet = contextlib.suppress(OSError, ValueError)
    for process in started:
        with quiet:
            if process.is_alive():
                process.terminate()
    end = clock() + QUIET
    for process in started:
        with quiet:
            process.join(max(0, end - clock()))
    late = []
    for process in started:
        with quiet:
            if process.is_alive():
                late.append(process)
                process.kill()
    end = clock() + QUIET
    for process in late:
        with quiet:
            process.join(max(0, end - clock()))
    # The pipe of a process that has ended ends, and its reader with it.
    over.set()
    end = clock() + QUIET
    for reader in readers:
        reader.join(max(0, end - clock()))
    for pipe in pipes:
        with quiet:
            pipe.close()
    running = 0
    for process in started:
        try:
            running += process.is_alive()
        except (OSError, ValueError):
            running += 1
    return running, sum(reader.is_alive() for reader in readers)


def side_by_side(client, tenants, case, stage, count, take, note):
    """One stage of a build in `count` writer processes.

    Each message of a writer is handed to `take`. The records of all their
    requests are looked up here, by the one reader of the audit report: read
    by each writer, the pages would be read once for each of them, and a
    writer would not find its records among those of the others. They are
    looked for as deep as they lie, because the other writers go on while
    one reports.

    A writer has ended well when it has said that it is done and its process
    has ended without an error. A writer that reports a failure, that ends
    in another way or from which no whole message arrives for `QUIET`
    seconds ends the stage, and every writer is stopped before this returns.
    Each pipe has a reader of its own, so a writer that stops in the middle
    of a message is silent like one that sends nothing. What the writers
    reported until then is counted; `note` gets the number of writers, and
    after a failure the number of those that were stopped before their last
    report, whose last requests are therefore in no count. The records of a
    stage that failed which were not yet compared are not compared. A writer
    or a reader that could not be stopped does not change the failure of
    the stage; `note` then says how many may still be running.
    """
    spawn = multiprocessing.get_context("spawn")
    layout = [(t.rw, t.cols) for t in tenants]
    managers = {t.manager[2]: t.manager for t in tenants}
    note["writers"] = count
    # Few messages wait here: a writer whose message is not taken waits.
    heard, over = queue.Queue(2 * count), threading.Event()
    started, pipes, readers, live, last = [], [], [], {}, {}
    try:
        for part in range(count):
            ours, theirs = spawn.Pipe(duplex=False)
            args = (client.origin, len(client.pending), layout, case, stage, part)
            process = spawn.Process(
                target=writer, args=(*args, count, theirs), daemon=True
            )
            process.start()
            started.append(process)
            theirs.close()
            pipes.append(ours)
            reader = threading.Thread(
                target=listen, args=(ours, part, heard, over), daemon=True
            )
            reader.start()
            readers.append(reader)
            live[part] = process
            last[part] = clock()
        while live:
            left = max(0, min(last.values()) + QUIET - clock())
            try:
                part, message = heard.get(timeout=left)
            except queue.Empty:
                raise Broken("writer") from None
            if part not in live:
                # The pipe of a writer that was done has ended.
                continue
            require(message is not None, "writer")
            last[part] = now = clock()
            kind, (records, early), *rest = message
            with client.lock:
                client.early.update(early)
                for idx, key, uid, status, name in records:
                    require(
                        key not in client.pending[idx] and key not in client.maybe[idx],
                        "audit",
                    )
                    if name is None:
                        client.pending[idx][key] = (uid, status)
                    else:
                        client.maybe[idx][key] = (uid, status)
                        client.named[idx][key] = name
            if kind == "failed":
                del live[part]
                if rest[0] == "http":
                    raise Problem(rest[1], "writer")
                raise Broken(rest[1])
            if kind == "done":
                process = live.pop(part)
                del last[part]
                process.join(QUIET)
                require(process.exitcode == 0, "writer")
            else:
                take(kind, *rest)
            require(all(now < seen + QUIET for seen in last.values()), "writer")
            for idx, manager in managers.items():
                if len(client.pending[idx]) >= 500 * count:
                    began = clock()
                    client.drain(manager, QUIET, deep=True)
                    # While this process read the report it did not listen,
                    # and a writer whose message was not taken had to wait.
                    away = clock() - began
                    last = {part: seen + away for part, seen in last.items()}
        for manager in managers.values():
            client.drain(manager, QUIET, deep=True)
    except BaseException:
        note["unreported_writers"] = len(live)
        raise
    finally:
        left = dismiss(started, readers, pipes, over)
        if any(left):
            note["writers_left_running"], note["readers_left_running"] = left


def stored(client, tenant):
    """The bytes that the installation counts as stored content of a tenant,
    if the tenant has a limit on them."""
    limits = client.call(tenant.rw, "/v1/limits")["limits"]
    used = [r.get("used") for r in limits if r["name"] == "quota.stored_bytes"]
    return used[0] if used and type(used[0]) is int else None


class Built:
    """A built fixture, described in a file so that later runs use it again.

    Building a level through the API takes hours, and the runs of the variants
    need the same fixture. The file names what the run that built it made: the
    prefix, the collections of each tenant with their documents and the
    sources that the Server gave them, and the lineages with what the replies
    to their appends showed. It holds no credential. A run that uses the
    fixture first writes into the file which document numbers and which mark
    for its keys it takes, so that a run which ends early leaves nothing that
    the next run would write again. After its windows it writes what it knows
    of the lineages. The file carries a digest of itself, and it is replaced
    as a whole.
    """

    KIND = "munarium level fixture"
    SIZES = (
        "name",
        "divided_by",
        "seed",
        "tenants",
        "users",
        "collections",
        "documents",
        "chunks",
        "lineages",
        "facts",
        "largest_lineage",
        "largest_collection",
        *LEVEL_SHAPE,
        *LEVEL_VECTORS,
        "vector_documents",
        "tenant_share",
    )

    def __init__(self, path, case):
        self.path = path
        self.sizes = {k: case[k] for k in self.SIZES}
        self.saved = None
        # The books of the lineages, which `reuse` makes for the run.
        self.books = []
        if path.exists():
            try:
                saved = json.loads(path.read_bytes(), object_pairs_hook=unique)
                self.check(case, saved)
            except (ValueError, LookupError, TypeError, AttributeError):
                # Whatever is not the file that this tool wrote.
                raise Broken("fixture") from None
            self.saved = saved

    @staticmethod
    def seal(saved):
        """The digest of everything in the file but the digest itself."""
        return sha(canonical({k: v for k, v in saved.items() if k != "sha256"}))

    def check(self, case, saved):
        """Everything that the file shows without the Server.

        It is of this tool, for this level, divisor and sizes, and unchanged
        since the tool wrote it: the digest covers the documents, the
        lineages, what is known of their facts and what the runs have taken. A
        fixture of other sizes is another fixture. A file of an earlier form
        of this tool is refused under a name of its own, because its
        collections are spread over the tenants in another way. The layout
        is the one of a build: the tenants with the collections that the
        case gives each, each document number of the case once and in the
        collection where a build puts it, the lineages of each tenant, each
        once, with at least the facts of the build. The first document of
        each collection is generated again and has the digest that the file
        holds, so a file of another generator is refused; the others are not
        generated again. The runs have taken numbers only above the ones of
        the build.
        """
        form = saved["schema"] if type(saved["schema"]) is int else None
        require(not (form in (1, 2, 3, 4) and saved["kind"] == self.KIND), OLDER)
        require(
            form == 5
            and saved["kind"] == self.KIND
            and saved["case"] == self.sizes
            and saved["sha256"] == self.seal(saved)
            and isinstance(saved["prefix"], str),
            "fixture",
        )
        count = case["tenants"]
        tenants, built = saved["tenants"], saved["built"]
        runs, following = saved["runs"], saved["next_document"]
        sizes = lineage_sizes(case)
        kb = case["document_kb"]
        digest = hashlib.sha256()
        numbers, names, ids, widest = [], [], [], 0
        plan = arranged(case)
        require(len(tenants) == count, "fixture")
        # Learned vectors where the level gives any, and what the build said
        # of them.
        learned = saved["vectors"]
        require(
            (learned is None) == (not plan.learned)
            and (
                learned is None
                # A file from before the kind was written has no "kind".
                or set(learned) - {"kind"} == set(VECTORS)
                and isinstance(learned["endpoint"], str)
                and learned["dimensions"] == DIMENSIONS
                and learned["collections"] == len(plan.learned)
                and isinstance(learned["spaces"], dict)
                and len(learned["spaces"]) == len(plan.learned)
                and all(isinstance(v, str) and v for v in learned["spaces"].values())
            ),
            "fixture",
        )
        for i, held in enumerate(tenants):
            require(len(held["collections"]) == plan.cols[i], "fixture")
            for j, col in enumerate(held["collections"]):
                names.append(col["name"])
                widest = max(widest, len(col["documents"]))
                for at, (n, source, content) in enumerate(col["documents"]):
                    require(
                        type(n) is int
                        and isinstance(source, str)
                        and source
                        and isinstance(content, str)
                        and re.fullmatch("[a-f0-9]{64}", content)
                        and (at or content == sha(document(case["seed"], n, kb)))
                        and 0 <= n < case["documents"]
                        and plan.place(n) == plan.starts[i] + j,
                        "fixture",
                    )
                    numbers.append(n)
                    digest.update(self.line(i, j, n, source, content))
            # Vectors are of the collections that the layout gives them, and
            # what the windows added to one has a number that a run took.
            mine = [held["collections"][j]["name"] for j in plan.learned_of(i)]
            require(
                learned is None or all(name in learned["spaces"] for name in mine),
                "fixture",
            )
            added = []
            for path, source, content in held["added"]:
                name, _, file = path.partition("/")
                number = int(file.split(".")[0])
                require(
                    name in mine
                    and case["documents"] <= number < following
                    and path == f"{name}/{number}.{'docx' if kb else 'txt'}"
                    and (source is None or isinstance(source, str) and source)
                    and re.fullmatch("[a-f0-9]{64}", content),
                    "fixture",
                )
                added.append(path)
            require(len(set(added)) == len(added), "fixture")
            due = sizes[i::count]
            require(len(held["lineages"]) == len(due), "fixture")
            for proof, size in zip(held["lineages"], due):
                seqs = [seq for seq, _ in proof["tail"]]
                words = [key for _, key in proof["tail"]] + proof["open"]
                require(
                    set(proof) == {"id", "count", "top", "tail", "open"}
                    and isinstance(proof["id"], str)
                    and type(proof["count"]) is int
                    and proof["count"] >= size
                    and all(type(seq) is int for seq in seqs)
                    and seqs == sorted(set(seqs))
                    and len(seqs) == min(50, proof["count"])
                    and proof["top"] == seqs[-1]
                    and all(isinstance(key, str) for key in words)
                    and len(set(words)) == len(words),
                    "fixture",
                )
                ids.append(proof["id"])
        require(
            len(names) == case["collections"]
            and all(isinstance(name, str) and name for name in names)
            and len(set(names)) == len(names)
            and len(numbers) == case["documents"]
            and set(numbers) == set(range(case["documents"]))
            and digest.hexdigest() == saved["documents_sha256"]
            and all(ids)
            and len(set(ids)) == len(ids)
            and built["verified_chunks"] == case["chunks"]
            and built["facts_loaded"] == case["facts"]
            and built["largest_lineage"] == max(sizes)
            and built["largest_collection"] == 10 * widest
            and type(built["writers"]) is int
            and built["writers"] >= 1
            and type(runs) is int
            and type(following) is int
            and runs >= -1
            and following >= case["documents"]
            and (runs >= 0 or following == case["documents"]),
            "fixture",
        )

    def write(self, saved):
        saved = dict(saved)
        saved["sha256"] = self.seal(saved)
        if self.saved is None:
            with self.path.open("xb") as output:
                output.write(canonical(saved))
        else:
            # A file of its own beside the fixture, so that nothing else is
            # written over and the fixture is whole at every moment.
            handle, step = tempfile.mkstemp(
                prefix=self.path.name + ".", dir=self.path.parent
            )
            try:
                with os.fdopen(handle, "wb") as output:
                    output.write(canonical(saved))
                os.replace(step, self.path)
            except BaseException:
                with contextlib.suppress(OSError):
                    os.unlink(step)
                raise
        self.saved = saved

    @staticmethod
    def proof(lineage, book):
        """What the replies to the appends of a lineage showed, for the run
        that uses the fixture next."""
        newest = book["order"][-50:]
        return {
            "id": lineage,
            "count": book["count"],
            "top": book["top"],
            "tail": [[seq, book["keys"][seq]] for seq in newest],
            "open": sorted(book["begun"]),
        }

    def lineages(self, level, i):
        return [self.proof(*pair) for pair in zip(level.lineages[i], level.books[i])]

    def save(self, case, data, level):
        """Describe the fixture that this run has built."""
        digest = hashlib.sha256()
        tenants = []
        for i, t in enumerate(level.tenants):
            held = {col: [] for col in t.cols}
            for path, (source, content) in t.sources.items():
                col, name = path.split("/")
                held[col].append([int(name.split(".")[0]), source, content])
            for j, col in enumerate(t.cols):
                held[col].sort()
                for n, source, content in held[col]:
                    digest.update(self.line(i, j, n, source, content))
            tenants.append(
                {
                    "collections": [{"name": c, "documents": held[c]} for c in t.cols],
                    "lineages": self.lineages(level, i),
                    "added": [],
                }
            )
        self.write(
            {
                "schema": 5,
                "kind": self.KIND,
                "case": self.sizes,
                "prefix": data["prefix"],
                "documents_sha256": digest.hexdigest(),
                "built": {
                    "verified_chunks": data["verified_chunks"],
                    "facts_loaded": data["facts_loaded"],
                    "largest_collection": data["fixture"]["largest_collection"],
                    "largest_lineage": data["fixture"]["largest_lineage"],
                    "writers": data["fixture"]["writers"],
                    "started_utc": data["started_utc"],
                },
                "tenants": tenants,
                "vectors": data["fixture"].get("vectors"),
                "next_document": case["documents"],
                "runs": -1,
            }
        )

    @staticmethod
    def line(i, j, n, source, content):
        return canonical([i, j, n, source, content]) + b"\n"

    def reserve(self, case, level):
        """Take the document numbers and the mark of this run, and say so in
        the file before the run sends anything that uses them."""
        saved = dict(self.saved)
        run, first = saved["runs"] + 1, saved["next_document"]
        count = sum(planned(case, p)[0]["document"] for p in ("sustained", "peak"))
        # And the one document of the build in the sustained window.
        count += bool(arranged(case).learned)
        saved.update(runs=run, next_document=first + count)
        self.write(saved)
        level.numbers = itertools.count(first)
        level.mark = f"r{run}." if run else ""
        return {"runs_before": run, "documents_before": first - case["documents"]}

    def added(self, tenant):
        """The documents that windows added to the collections with learned
        vectors. A later run can get them from the index that is in use."""
        with tenant.guard:
            # An upload without a reply has no source yet.
            held = {path: (None, content) for path, content in tenant.pending.items()}
            held.update(tenant.sources)
            sources = sorted(held.items())
        found = []
        for path, (source, content) in sources:
            col, _, name = path.partition("/")
            number = int(name.split(".")[0])
            if col in tenant.learned and number >= self.sizes["documents"]:
                found.append([path, source, content])
        return found

    def keep_added(self, tenants):
        """Write those documents into the file."""
        saved = dict(self.saved)
        saved["tenants"] = [
            dict(held, added=self.added(t))
            for held, t in zip(saved["tenants"], tenants)
        ]
        self.write(saved)

    def record(self, level):
        """After the windows: what this run knows of every lineage. A run
        that ends before leaves what the file held, and the next run takes
        the facts above that as they are."""
        saved = dict(self.saved)
        saved["tenants"] = [
            dict(held, lineages=self.lineages(level, i), added=self.added(t))
            for i, (held, t) in enumerate(zip(saved["tenants"], level.tenants))
        ]
        self.write(saved)


def reuse(case, credentials, client, fixture, data, store):
    """The tenants of a fixture that an earlier run built, as `setup` returns
    them. No document of the fixture is ingested and no index is built.

    The file was compared with the runner when it was read. Here it is
    compared with the Server, and first by reading only, with the credentials
    of the run: the settings of every tenant, a search in each of its
    collections, which answers with a document of that collection under the
    source that the file names, and the newest facts of each of its lineages.
    Only when all tenants have passed does the run set its provider and issue
    tokens; then a user searches every collection that all users may read.
    """
    saved = store.saved
    prefix, built = saved["prefix"], saved["built"]
    learned = saved["vectors"]
    if learned and learned["endpoint"] != endpoint(fixture):
        raise Broken(MOVED)
    # A file from before the kind was written holds random directions.
    if learned and learned.get("kind", "random directions") != vector_kind(case):
        raise Broken(OTHER_VECTORS)
    data.update(
        prefix=prefix, settings=[], loaded=0, verified_chunks=built["verified_chunks"]
    )
    data["fixture"] = {"largest_collection": built["largest_collection"]}
    tenants, asked = [], []
    store.books = []
    for i, (pair, held) in enumerate(zip(credentials, saved["tenants"])):
        rw = (pair["rw"], prefix + "-writer", i)
        manager = (pair["mgmt"], prefix + "-manager", i)
        cols = [col["name"] for col in held["collections"]]
        tenant = Tenant(client.call, rw, manager, cols, [], case["seed"])
        tenant.kb = case["document_kb"]
        tenant.split(case["turn_collections"])
        tenant.learned = [cols[j] for j in arranged(case).learned_of(i)]
        data["settings"].append(installed(case, client, tenant))
        queries = {}
        for path, source, content in held["added"]:
            if source is None:
                tenant.pending[path] = content
            else:
                tenant.sources[path] = (source, content)
        for col in held["collections"]:
            for n, source, content in col["documents"]:
                tenant.sources[tenant.path(col["name"], n)] = (source, content)
                tenant.counts[col["name"]] += 10
                queries.setdefault(col["name"], words(tenant.seed, n))
        try:
            for col in tenant.learned:
                tenant.fitted(col, learned["spaces"][col])
            for col, query in queries.items():
                tenant.search(rw, col, query=query)
            store.books.append([Level.known(tenant, p) for p in held["lineages"]])
        except (Broken, Problem):
            raise Broken("fixture") from None
        client.drain(manager)
        tenants.append(tenant)
        asked.append(queries)
    data["fixture"].update(laid_out(tenants))
    if learned:
        data["fixture"]["vectors"] = learned
    data["users_per_tenant"] = user_counts(case)
    for t, size, queries in zip(tenants, data["users_per_tenant"], asked):
        t.provider(endpoint(fixture))
        # The tokens of the users are issued when the run opens.
        t.readers = [(None, f"{t.cols[0]}u{n}", t.rw[2]) for n in range(size)]
        actor = t.reader(t.readers[0][1], 3600)
        for col in t.cols[:-1]:
            if col in queries:
                try:
                    t.search(actor, col, query=queries[col])
                except (Broken, Problem):
                    raise Broken("fixture") from None
        client.drain(t.manager)
    return tenants


def laid_out(tenants):
    """The layout as it was built: the collections of each tenant, how many
    of them the level gives learned vectors, and the fewest and the most
    passages of such a collection."""
    sizes = [t.counts[col] for t in tenants for col in t.learned]
    return {
        "collections_of_tenants": [len(t.cols) for t in tenants],
        "vector_collections_of_tenants": [len(t.learned) for t in tenants],
        "vector_passages": [min(sizes), max(sizes)] if sizes else [],
    }


def endpoint(fixture):
    """Where the Servers reach the stand-in of this run."""
    host, port = fixture.server_address[:2]
    return f"http://{host}:{port}"


def serve_from_parts(client, tenants, width):
    """Every collection of the fixture is served from index parts: its parts
    are built, put into the serving place and the collection is switched to
    them. A collection that is switched already is left as it is. Up to `width`
    build jobs are under way at once, the largest collections first; each
    builder of the installation runs one job at a time."""
    start = clock()
    waiting, total = [], 0
    for t in tenants:
        idents = t.identities()
        for col in t.cols:
            total += 1
            current = t.rollout(idents[col])
            if not current or current["serving"] != "datastore":
                waiting.append((t, col, idents[col], current))
    waiting.sort(key=lambda row: -row[0].counts[row[1]])
    built = len(waiting)
    limit = start + 3600 + sum(t.counts[col] for t, col, *_ in waiting) // 50
    running = []
    while waiting or running:
        while waiting and len(running) < width:
            t, col, ident, current = waiting.pop(0)
            job = t.build_job({"kind": "backfill", "collection_id": ident})
            running.append((t, col, ident, current, job))
        still = []
        for t, col, ident, current, job in running:
            job = t.job_state(job)
            if job["state"] in ("pending", "running"):
                still.append((t, col, ident, current, job))
                continue
            done = job["state"] == "succeeded"
            require(done and (job.get("result") or {}).get("complete") is True, "parts")
            t.switch_to_parts(col, ident, current)
        running = still
        if running:
            require(clock() < limit, "parts")
            time.sleep(2)
        for t in tenants:
            if len(client.pending[t.rw[2]]) >= 500:
                client.drain(t.manager)
    for t in tenants:
        client.drain(t.manager)
        t.engines = Counter()
    return {
        "builds_at_once": width,
        "collections": total,
        "built_in_this_run": built,
        "build_ms": (clock() - start) * 1000,
    }


def teach(case, client, tenants, fixture):
    """Learned vectors for the collections that the level gives them, one
    collection after the other, and what the fixture then says of them. The
    vectors come from the stand-in, and the stand-in has counted a request
    for every passage."""
    start, before = clock(), sum(fixture.embedded)
    passages, spaces = 0, {}
    for t in tenants:
        if not t.learned:
            continue
        name = t.vectors(endpoint(fixture))
        for col in t.learned:
            passages += t.learn(col, name, lambda t=t: client.drain(t.manager))[
                "chunks"
            ]
            said = t.bound(col).get("stages") or []
            space = next(
                (s.get("identity") for s in said if s.get("stage") == "embedding"),
                None,
            )
            require(space, "vectors")
            t.spaces[col] = spaces[col] = space
        client.drain(t.manager)
    require(sum(fixture.embedded) - before >= passages, "vectors")
    return {
        "source": STAND_IN,
        "kind": vector_kind(case),
        "endpoint": endpoint(fixture),
        "dimensions": DIMENSIONS,
        "collections": sum(len(t.learned) for t in tenants),
        "passages": passages,
        "build_ms": (clock() - start) * 1000,
        "spaces": spaces,
    }


def load_documents(case, client, tenants, data):
    """Ingest the documents of a fixture and return the digest of their list.

    Each number is assigned once. With several generators as many processes
    send the documents side by side; the list and its digest are the same
    whatever their number.
    """
    # The additional freshness document goes to the busy tenant.
    placement = [(t, c) for t in tenants for c in t.cols]
    manifest = hashlib.sha256()
    writers = case.get("generators", 1)
    if "generators" in case:
        data.setdefault("fixture", {})["writers"] = writers
    if writers > 1:
        # Each number is reported once, with the place that it has here.
        digests = [None] * case["documents"]

        def take(kind, rows, bytes_sent):
            for t, counts in zip(tenants, bytes_sent):
                t.sent = [a + b for a, b in zip(t.sent, counts)]
            for n, place, source, digest in rows:
                t, col = placement[place]
                require(
                    digests[n] is None and place == placed(case, n, len(placement)),
                    "loaded",
                )
                digests[n] = digest
                t.sources[t.path(col, n)] = (source, digest)
                t.counts[col] += 10
                data["loaded"] += 1

        note = data["fixture"]
        side_by_side(client, tenants, case, "documents", writers, take, note)
        require(None not in digests, "loaded")
        for n, digest in enumerate(digests):
            place = placed(case, n, len(placement))
            manifest.update(canonical([n, place, digest]) + b"\n")
    for n in range(case["documents"] if writers == 1 else 0):
        place = placed(case, n, len(placement))
        t, col = placement[place]
        manifest.update(canonical([n, place, t.ingest(col, n)]) + b"\n")
        data["loaded"] += 1
        if len(client.pending[t.rw[2]]) >= 500:
            client.drain(t.manager)
    return manifest.hexdigest()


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
        plan = arranged(case) if case.get("largest_collection") else None
        if plan:
            ncols = plan.cols[i]
        cols = [f"{prefix}t{i}c{j}" for j in range(ncols)]
        tenant = Tenant(client.call, rw, manager, cols, [], case["seed"])
        tenant.kb = case.get("document_kb")
        tenant.split(case.get("turn_collections"))
        if plan:
            tenant.learned = [cols[j] for j in plan.learned_of(i)]
        data["settings"].append(installed(case, client, tenant))
        tenant.configure(endpoint(fixture))
        tenants.append(tenant)

    start = clock()
    try:
        data["dataset_sha256"] = load_documents(case, client, tenants, data)
        data["load_ms"] = (clock() - start) * 1000
        start = clock()
        for t in tenants:
            t.build([])
            data["verified_chunks"] += sum(t.counts.values())
        data["build_ms"] = (clock() - start) * 1000
        require(data["verified_chunks"] == case["chunks"], "chunks")
        if any(t.learned for t in tenants):
            data.setdefault("fixture", {})["vectors"] = teach(
                case, client, tenants, fixture
            )
    except BaseException:
        # What was sent is said also when the build of the fixture fails.
        if case.get("largest_collection"):
            counted(data, tenants)
        raise
    if case.get("largest_collection"):
        data.setdefault("fixture", {})["largest_collection"] = max(
            n for t in tenants for n in t.counts.values()
        )
        data["fixture"].update(laid_out(tenants))
        loaded(data, client, tenants)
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


def ops_targets(args):
    """The ops address of every Server, each once."""
    given = args.ops if isinstance(args.ops, list) else [args.ops]
    origins = [target(address, args.allow_host) for address in given]
    require(len(set(given)) == len(given), "inputs")
    return origins


def one_each(case, origins):
    """A level's ops addresses: one for each Server of the run, and no two
    that answer for one process."""
    require(len(origins) == servers(case), "inputs")
    named = [p for p in (append_state(o)["process"] for o in origins) if p]
    require(len(set(named)) == len(named), "inputs")


def execute(
    case, args, data, *, credentials=None, extra=None, scenario=None, prepare=None
):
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
    data["refusals_without_record"] = client.bare
    ops = ops_targets(args)
    if case.get("name") in LEVELS:
        one_each(case, ops)
    first = [sample(origin) for origin in ops]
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
        counters_before=added([counts for counts, _ in first]),
        stage="setup",
    )
    port = getattr(args, "stand_in_port", None) or 0
    host = getattr(args, "stand_in_host", None) or "127.0.0.1"
    topics = topics_of(case)
    with contextlib.closing(client), stand_in((host, port), topics) as fixture:
        tenants = (prepare or setup)(case, creds, client, fixture, data)
        foreign = (creds[1]["rw"], data["prefix"] + "-other", 1)
        if scenario:
            scenario(case, tenants, foreign, fixture, data, client)
        else:
            scenarios(case, tenants, foreign, fixture, data)
        data["stage"] = "audit"
        for i, pair in enumerate(creds):
            client.drain((pair["mgmt"], "observer", i))
        data["audited"] = client.checked
        # A run with a loss took them before its read back.
        last = client.last_samples or [sample(origin) for origin in ops]
        data["counters_after"] = added([counts for counts, _ in last])
        # Server by Server: a loss on one must not be hidden by another that
        # was restarted and counts from nothing again.
        for (before, was), (after, now) in zip(first, last):
            # Only a run with a loss may find another process in its place.
            check_loss(before, after, replaced=bool(case.get("loss")) and was != now)
        if extra:
            extra(client, tenants, fixture)
            data["audited"] = client.checked
        data["checks"]["audit"] = "passed"
        data["stage"] = "done"


def level_execute(case, args, data):
    path = getattr(args, "fixture", None)
    store = Built(path, case) if path else None

    def named(case, tenants, *rest):
        # The installation's names of the tenants, which a sealed table carries.
        prefix = getattr(args, "tenant_prefix", None)
        for i, tenant in enumerate(tenants):
            tenant.name = prefix and f"{prefix}{i}"
        record = getattr(args, "loss_record", None)
        level_scenarios(
            case,
            tenants,
            *rest,
            store=store,
            servers=ops_targets(args),
            loss=record and {"record": record, "wait": args.loss_wait},
        )

    def prepare(*parts):
        if store and store.saved:
            return reuse(*parts, store)
        return setup(*parts)

    # A fixture with learned vectors at another address of the stand-in is
    # refused before the first request.
    if store and store.saved and store.saved["vectors"]:
        port = getattr(args, "stand_in_port", None)
        host = getattr(args, "stand_in_host", None) or "127.0.0.1"
        require(store.saved["vectors"]["endpoint"] == f"http://{host}:{port}", MOVED)
    progress = getattr(args, "progress", None)
    watcher = Progress(progress, data) if progress else None
    if watcher:
        watcher.start()
    try:
        execute(case, args, data, scenario=named, prepare=prepare)
    finally:
        if watcher:
            watcher.stop.set()
            watcher.join()
            watcher.write()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=(*NAMES, *LEVELS))
    parser.add_argument(
        "--divide",
        type=int,
        default=1,
        help="level cases: divide sizes and rates; the run then shows a shape, no level",
    )
    parser.add_argument(
        "--variant",
        choices=sorted(VARIANT_RUNS),
        help="level cases: one run of one of the seven variants",
    )
    parser.add_argument(
        "--tenant-prefix",
        help="level cases: tenant i is named by this prefix and i; needed for Code Mode",
    )
    parser.add_argument(
        "--fixture",
        type=Path,
        help="level cases: file of the built fixture; written by the run that "
        "builds it, used again by every later run that names it",
    )
    parser.add_argument(
        "--document-kb",
        type=int,
        help="level cases: thousands of bytes of a document, in place of the "
        "level's; the run then shows a shape, no level",
    )
    parser.add_argument(
        "--turn-collections",
        type=int,
        help="level cases: collections that one turn searches, in place of the "
        "level's; the run then shows a shape, no level",
    )
    parser.add_argument(
        "--generators",
        type=int,
        default=1,
        help="level cases: processes that write the fixture side by side",
    )
    parser.add_argument(
        "--queries",
        choices=("mix", "common"),
        help="level cases: the words of searches and turns. `mix` (the default) "
        "draws them in the shares of the case; `common` asks every time for "
        "words of every passage, the worst case, which shows no level",
    )
    parser.add_argument(
        "--parts",
        type=int,
        help="level cases: the installation serves from index parts. The fixture "
        "builds them and switches every collection, with this many build jobs "
        "under way at once; every search must then be answered from parts",
    )
    parser.add_argument(
        "--stand-in-port",
        type=int,
        help="level cases: the loopback port of the stand-in. Learned vectors "
        "belong to the address of their source, so a fixture with them is used "
        "again only at the port of the run that built it",
    )
    parser.add_argument(
        "--stand-in-host",
        help="level cases: the address of this machine that the stand-in listens "
        "at and that every Server reaches it by; loopback without it",
    )
    parser.add_argument(
        "--servers",
        type=int,
        help="level cases: the Servers that the level itself runs, each with one "
        "--ops; a variant servers-N names its own",
    )
    parser.add_argument(
        "--progress",
        type=Path,
        help="level cases: file that says every ten seconds where the run is",
    )
    parser.add_argument(
        "--loss-record",
        type=Path,
        help="level cases: a run with a loss. After the windows the runner waits "
        "for this file, which says in UTC when the machine was lost, when it "
        "returned and when the repair ended (lost_utc, returned_utc, "
        "repaired_utc), reads back what the windows wrote and says what the "
        "run shows of the loss",
    )
    parser.add_argument(
        "--loss-wait",
        type=int,
        default=7200,
        help="level cases: seconds that the runner waits for the loss record",
    )
    parser.add_argument("--seconds", type=int, help="level cases: sustained window")
    parser.add_argument("--peak-seconds", type=int, help="level cases: peak window")
    parser.add_argument("--target", required=True)
    parser.add_argument(
        "--ops",
        action="append",
        required=True,
        help="the ops address of a Server; once for each Server",
    )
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
    shape = (args.divide, args.seconds, args.peak_seconds, args.variant)
    shape += (args.tenant_prefix, args.fixture)
    shape += (args.document_kb, args.turn_collections, args.stand_in_port)
    shape += (args.stand_in_host, args.servers, args.progress, args.loss_record)
    shape += (args.queries, args.parts)
    if args.stand_in_port is not None and not 0 < args.stand_in_port < 65536:
        parser.error("invalid port")
    if args.parts is not None and not 1 <= args.parts <= 64:
        parser.error("invalid number of builds")
    if args.name in NAMES and (shape != (1, *[None] * 14) or args.generators != 1):
        parser.error("these options belong to the level cases only")
    try:
        if args.name in LEVELS:
            case = load_level(
                args.name,
                divide=args.divide,
                seconds=args.seconds,
                peak_seconds=args.peak_seconds,
                variant=args.variant,
                document_kb=args.document_kb,
                turn_collections=args.turn_collections,
                generators=args.generators,
            )
            if args.servers is not None:
                variant = args.variant or ""
                if not 1 <= args.servers <= 16 or variant.startswith("servers-"):
                    parser.error("invalid number of Servers")
                if args.servers > 1:
                    case["servers"] = args.servers
            if args.loss_record:
                case["loss"] = True
            if args.queries == "common":
                case["queries"] = "common"
            if args.parts:
                case["parts"] = args.parts
            return record(args.output, case, args, runner=level_execute)
        return record(args.output, load(args.name), args)
    except (ValueError, OSError):
        parser.error("invalid workload or output unavailable")


if __name__ == "__main__":
    raise SystemExit(main())
