# SPDX-License-Identifier: Apache-2.0
"""Complete evidence pages: every page field is required, on the real REST
planes, so an incomplete reply can never read as an empty or a final page."""

from __future__ import annotations

import asyncio
import json
import socket
import threading
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import replace
from typing import Any

import httpx
import pytest

from munarium_client import (
    AsyncMunariumClient,
    ForbiddenError,
    InvalidInputError,
    MunariumClient,
    TransportError,
    UnexpectedError,
    UnsupportedError,
)
from munarium_client import rest_planes as p
from munarium_client._options import ClientOptions
from munarium_client.rest import AsyncRestTransport, SyncRestTransport

EVIDENCE_ID = "ev-table-1"
OPTIONS = ClientOptions("http://127.0.0.1:1", token="devtoken", uid="user-1", read_retries=0)
GRPC_OPTIONS = ClientOptions("127.0.0.1:1", token="devtoken", uid="user-1")
PAGE_FIELDS = ("evidence_id", "from", "rows", "total", "has_more")

Handler = Callable[[httpx.Request], httpx.Response]


def page(start: int, rows: list[Any], total: int, has_more: bool) -> dict[str, Any]:
    return {
        "evidence_id": EVIDENCE_ID,
        "from": start,
        "rows": rows,
        "total": total,
        "has_more": has_more,
    }


def without(body: dict[str, Any], field: str) -> dict[str, Any]:
    return {k: v for k, v in body.items() if k != field}


def call(mode: str, handler: Handler, method: str, *args: Any, **kwargs: Any) -> Any:
    """Run one evidence method through the sync or the async REST plane."""
    mock = httpx.MockTransport(handler)
    if mode == "sync":
        sync = SyncRestTransport(OPTIONS, transport=mock)
        try:
            return getattr(p.RestEvidence(sync), method)(*args, **kwargs)
        finally:
            sync.close()

    async def run() -> Any:
        t = AsyncRestTransport(OPTIONS, transport=mock)
        try:
            return await getattr(p.AsyncRestEvidence(t), method)(*args, **kwargs)
        finally:
            await t.close()

    return asyncio.run(run())


both = pytest.mark.parametrize("mode", ["sync", "async"])


@both
@pytest.mark.parametrize("field", PAGE_FIELDS)
def test_a_page_without_one_of_its_fields_is_refused(mode: str, field: str) -> None:
    body = without(page(0, [], 0, False), field)
    with pytest.raises(UnexpectedError):
        call(mode, lambda _: httpx.Response(200, json=body), "rows", EVIDENCE_ID)


@both
@pytest.mark.parametrize("field", PAGE_FIELDS)
def test_a_null_page_field_is_refused(mode: str, field: str) -> None:
    body = {**page(0, [], 0, False), field: None}
    with pytest.raises(UnexpectedError):
        call(mode, lambda _: httpx.Response(200, json=body), "rows", EVIDENCE_ID)


@both
@pytest.mark.parametrize(
    ("field", "value"),
    [
        ("from", -1),
        ("from", "0"),
        ("from", False),
        ("total", -1),
        ("total", "0"),
        ("total", 0.0),
        ("has_more", "false"),
        ("has_more", 0),
        ("rows", {}),
        ("rows", ["cell"]),
    ],
)
def test_a_page_field_of_the_wrong_kind_is_refused(mode: str, field: str, value: object) -> None:
    body = {**page(0, [], 0, False), field: value}
    with pytest.raises(UnexpectedError):
        call(mode, lambda _: httpx.Response(200, json=body), "rows", EVIDENCE_ID)


def test_a_refused_page_names_the_field_and_no_row_value() -> None:
    body = page(0, ["cell-text-1"], 1, False)
    with pytest.raises(UnexpectedError) as caught:
        call("sync", lambda _: httpx.Response(200, json=body), "rows", EVIDENCE_ID)
    assert "rows" in str(caught.value)
    assert "cell-text-1" not in str(caught.value)


# ---------------------------------------------------------------------------
# Whole-table read (all_rows) and verified count (count_rows)
# ---------------------------------------------------------------------------


def scripted(responses: list[httpx.Response]) -> tuple[Handler, list[httpx.Request]]:
    """Return a mock handler that serves responses in order and records requests."""
    seen: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        if len(seen) > len(responses):
            raise AssertionError(f"unexpected request #{len(seen)} past scripted replies")
        # A fresh copy: httpx binds a served response to one client's stream.
        reply = responses[len(seen) - 1]
        return httpx.Response(reply.status_code, content=reply.content)

    return handler, seen


helpers = pytest.mark.parametrize("helper", ["all_rows", "count_rows"])


@both
def test_contiguous_pages_assemble_rows_and_verify_count(mode: str) -> None:
    rows = [{"id": str(i), "v": f"row-{i}"} for i in range(5)]
    replies = [
        httpx.Response(200, json=page(0, rows[0:2], 5, True)),
        httpx.Response(200, json=page(2, rows[2:4], 5, True)),
        httpx.Response(200, json=page(4, rows[4:5], 5, False)),
    ]

    handler, seen = scripted(replies)
    got = call(mode, handler, "all_rows", EVIDENCE_ID, page_size=2)
    assert got == rows
    assert [(r.url.params.get("from"), r.url.params.get("limit")) for r in seen] == [
        ("0", "2"),
        ("2", "2"),
        ("4", "2"),
    ]

    handler_c, seen_c = scripted(replies)
    count = call(mode, handler_c, "count_rows", EVIDENCE_ID, page_size=2)
    assert count == 5
    assert len(seen_c) == 3, "count_rows must verify every page, not trust page 0 total"


@both
def test_default_page_size_and_server_clamped_pages(mode: str) -> None:
    rows = [{"id": "0"}, {"id": "1"}, {"id": "2"}]
    replies = [
        httpx.Response(200, json=page(0, rows[0:2], 3, True)),
        httpx.Response(200, json=page(2, rows[2:3], 3, False)),
    ]

    handler, seen = scripted(replies)
    got = call(mode, handler, "all_rows", EVIDENCE_ID)
    assert got == rows
    assert [(r.url.params.get("from"), r.url.params.get("limit")) for r in seen] == [
        ("0", "1000"),
        ("2", "1000"),
    ]

    handler_c, seen_c = scripted(replies)
    assert call(mode, handler_c, "count_rows", EVIDENCE_ID, page_size=10_000) == 3
    assert [(r.url.params.get("from"), r.url.params.get("limit")) for r in seen_c] == [
        ("0", "10000"),
        ("2", "10000"),
    ]


@both
def test_verified_empty_table_returns_empty_and_zero(mode: str) -> None:
    replies = [httpx.Response(200, json=page(0, [], 0, False))]

    handler, seen = scripted(replies)
    assert call(mode, handler, "all_rows", EVIDENCE_ID) == []
    assert len(seen) == 1

    handler_c, seen_c = scripted(replies)
    assert call(mode, handler_c, "count_rows", EVIDENCE_ID) == 0
    assert len(seen_c) == 1


@both
def test_sealed_nulls_empty_strings_and_quoted_line_breaks_survive_paging(mode: str) -> None:
    rows = [
        {"region": "EMEA", "amount": "10.00", "note": None},
        {"region": "AMER", "amount": None, "note": ""},
        {"region": "APAC", "amount": "0.00", "note": 'line 1\n"quoted"'},
    ]
    replies = [
        httpx.Response(200, json=page(0, rows[0:2], 3, True)),
        httpx.Response(200, json=page(2, rows[2:3], 3, False)),
    ]

    handler, _ = scripted(replies)
    got = call(mode, handler, "all_rows", EVIDENCE_ID, page_size=2)
    assert got == rows
    assert got[0]["note"] is None
    assert got[1]["note"] == ""
    assert got[1]["amount"] is None
    assert got[2]["note"] == 'line 1\n"quoted"'

    one_col = [{"text": None}, {"text": ""}]
    one_col_replies = [
        httpx.Response(200, json=page(0, one_col[0:1], 2, True)),
        httpx.Response(200, json=page(1, one_col[1:2], 2, False)),
    ]
    handler_1, _ = scripted(one_col_replies)
    got_1 = call(mode, handler_1, "all_rows", EVIDENCE_ID, page_size=1)
    assert got_1 == one_col
    assert got_1[0]["text"] is None
    assert got_1[1]["text"] == ""


@both
@helpers
@pytest.mark.parametrize(
    ("name", "replies", "page_size", "max_requests"),
    [
        (
            "unverified_empty_table",
            [httpx.Response(200, json=page(0, [], 2, False))],
            2,
            1,
        ),
        (
            "changed_total_smaller",
            [
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, True)),
                httpx.Response(200, json=page(2, [{"a": "3"}], 3, False)),
            ],
            2,
            2,
        ),
        (
            "changed_total_larger",
            [
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, True)),
                httpx.Response(200, json=page(2, [{"a": "3"}, {"a": "4"}], 5, True)),
            ],
            2,
            2,
        ),
        (
            "final_false_short_of_total",
            [httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, False))],
            2,
            1,
        ),
        (
            "has_more_true_at_total",
            [httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 2, True))],
            2,
            1,
        ),
        (
            "non_zero_first_page",
            [httpx.Response(200, json=page(1, [{"a": "2"}], 2, False))],
            2,
            1,
        ),
        (
            "lost_page_gap",
            [
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 6, True)),
                httpx.Response(200, json=page(4, [{"a": "5"}, {"a": "6"}], 6, False)),
            ],
            2,
            2,
        ),
        (
            "duplicate_page_reply",
            [
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, True)),
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, True)),
            ],
            2,
            2,
        ),
        (
            "changed_total_on_a_page_that_fills_the_first_total",
            [
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, True)),
                httpx.Response(200, json=page(2, [{"a": "3"}, {"a": "4"}], 5, False)),
            ],
            2,
            2,
        ),
        (
            "repeated_page_that_fills_the_total",
            [
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, True)),
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, False)),
            ],
            2,
            2,
        ),
        (
            "shifted_first_page_that_fills_the_total",
            [httpx.Response(200, json=page(1, [{"a": "2"}, {"a": "3"}], 2, False))],
            2,
            1,
        ),
        (
            "empty_page_with_has_more_on_first",
            [httpx.Response(200, json=page(0, [], 2, True))],
            2,
            1,
        ),
        (
            "empty_page_with_has_more_in_middle",
            [
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, True)),
                httpx.Response(200, json=page(2, [], 4, True)),
            ],
            2,
            2,
        ),
        (
            "overfull_page_exceeds_page_size",
            [httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}, {"a": "3"}], 3, False))],
            2,
            1,
        ),
        (
            "rows_exceed_total",
            [httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}, {"a": "3"}], 2, False))],
            5,
            1,
        ),
        (
            "different_evidence_id_on_first",
            [httpx.Response(200, json={**page(0, [{"a": "1"}], 1, False), "evidence_id": "ev-x"})],
            2,
            1,
        ),
        (
            "different_evidence_id_in_middle",
            [
                httpx.Response(200, json=page(0, [{"a": "1"}], 2, True)),
                httpx.Response(
                    200, json={**page(1, [{"a": "2"}], 2, False), "evidence_id": "ev-other"}
                ),
            ],
            1,
            2,
        ),
        (
            "malformed_page_in_middle_missing_has_more",
            [
                httpx.Response(200, json=page(0, [{"a": "1"}, {"a": "2"}], 4, True)),
                httpx.Response(
                    200, json=without(page(2, [{"a": "3"}, {"a": "4"}], 4, False), "has_more")
                ),
            ],
            2,
            2,
        ),
    ],
    ids=lambda v: v if isinstance(v, str) else None,
)
def test_malformed_sequence_fails_whole_read_with_bounded_requests(
    mode: str,
    helper: str,
    name: str,
    replies: list[httpx.Response],
    page_size: int,
    max_requests: int,
) -> None:
    _ = name
    handler, seen = scripted(replies)
    with pytest.raises(UnexpectedError) as caught:
        call(mode, handler, helper, EVIDENCE_ID, page_size=page_size)
    assert not caught.value.transient
    assert len(seen) == max_requests


def test_sequence_error_omits_row_values() -> None:
    replies = [httpx.Response(200, json=page(0, [{"note": "cell-value-99"}], 2, False))]
    handler, _ = scripted(replies)
    with pytest.raises(UnexpectedError) as caught:
        call("sync", handler, "all_rows", EVIDENCE_ID, page_size=2)
    assert "cell-value-99" not in str(caught.value)


@both
@helpers
def test_refusal_between_pages_passes_through_unchanged(mode: str, helper: str) -> None:
    problem = {
        "type": "https://munarium.ioka.io/problems/forbidden",
        "title": "forbidden",
        "status": 403,
        "detail": "access withdrawn",
    }
    replies = [
        httpx.Response(200, json=page(0, [{"a": "1"}], 2, True)),
        httpx.Response(403, json=problem),
    ]
    handler, seen = scripted(replies)
    with pytest.raises(ForbiddenError):
        call(mode, handler, helper, EVIDENCE_ID, page_size=1)
    assert len(seen) == 2


@both
@helpers
def test_withdrawn_evidence_access_between_pages_keeps_its_status(mode: str, helper: str) -> None:
    # The registry has no typed error for this slug, so the status carries it.
    problem = {
        "type": "https://munarium.ioka.io/problems/evidence-forbidden",
        "title": "evidence-forbidden",
        "status": 403,
        "detail": "clearance withdrawn",
    }
    handler, seen = scripted(
        [
            httpx.Response(200, json=page(0, [{"a": "1"}], 2, True)),
            httpx.Response(403, json=problem),
        ]
    )
    with pytest.raises(UnexpectedError, match="clearance withdrawn") as caught:
        call(mode, handler, helper, EVIDENCE_ID, page_size=1)
    assert caught.value.status == 403
    assert len(seen) == 2


@both
@helpers
@pytest.mark.parametrize("bad_size", [0, -1, False, True])
def test_invalid_page_size_is_refused_before_any_request(
    mode: str, helper: str, bad_size: int
) -> None:
    handler, seen = scripted([])
    with pytest.raises(InvalidInputError):
        call(mode, handler, helper, EVIDENCE_ID, page_size=bad_size)
    assert seen == []


@helpers
def test_grpc_refuses_whole_table_helpers(helper: str) -> None:
    with MunariumClient.grpc(GRPC_OPTIONS) as client:
        with pytest.raises(UnsupportedError, match="GET /v1/evidence/\\{id\\}/rows"):
            getattr(client.evidence, helper)(EVIDENCE_ID)


@helpers
async def test_async_grpc_refuses_whole_table_helpers(helper: str) -> None:
    async with AsyncMunariumClient.grpc(GRPC_OPTIONS) as client:
        with pytest.raises(UnsupportedError, match="GET /v1/evidence/\\{id\\}/rows"):
            await getattr(client.evidence, helper)(EVIDENCE_ID)


def test_a_page_that_only_names_from_by_its_python_name_is_refused() -> None:
    # ``from_`` is how Python code builds the model; the wire field is ``from``.
    body = {**without(page(0, [], 0, False), "from"), "from_": 0}
    with pytest.raises(UnexpectedError):
        call("sync", lambda _: httpx.Response(200, json=body), "rows", EVIDENCE_ID)


@both
@helpers
@pytest.mark.parametrize("body", [b"", b"null", b"[]"])
def test_a_success_reply_without_a_page_is_refused(mode: str, helper: str, body: bytes) -> None:
    with pytest.raises(UnexpectedError):
        call(mode, lambda _: httpx.Response(200, content=body), helper, EVIDENCE_ID)


# ---------------------------------------------------------------------------
# Replies cut off in transit, retries and cancellation
# ---------------------------------------------------------------------------


def reply(body: dict[str, Any], *, cut: bool = False, sized: bool = True) -> bytes:
    """One raw HTTP reply. ``cut`` closes the connection halfway through the body."""
    data = json.dumps(body).encode()
    size = f"content-length: {len(data)}\r\n" if sized else ""
    head = f"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n{size}connection: close\r\n\r\n"
    return head.encode() + (data[: len(data) // 2] if cut else data)


@contextmanager
def loopback(replies: list[bytes]) -> Iterator[tuple[str, list[str]]]:
    """Serve the raw replies in order on loopback and record the page starts asked for."""
    starts: list[str] = []
    listener = socket.create_server(("127.0.0.1", 0))

    def serve() -> None:
        for raw in replies:
            try:
                conn, _ = listener.accept()
            except OSError:
                return
            with conn:
                head = b""
                while b"\r\n\r\n" not in head:
                    head += conn.recv(4096)
                target = head.split(b" ", 2)[1].decode()
                starts.append(httpx.URL(target).params["from"])
                conn.sendall(raw)
                conn.shutdown(socket.SHUT_WR)

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{listener.getsockname()[1]}", starts
    finally:
        listener.close()
        thread.join(5)


def call_loopback(mode: str, base: str, retries: int, helper: str) -> Any:
    options = replace(OPTIONS, endpoint=base, read_retries=retries)
    if mode == "sync":
        with MunariumClient.rest(options) as client:
            return getattr(client.evidence, helper)(EVIDENCE_ID, page_size=1)

    async def run() -> Any:
        async with AsyncMunariumClient.rest(options) as client:
            return await getattr(client.evidence, helper)(EVIDENCE_ID, page_size=1)

    return asyncio.run(run())


FIRST = page(0, [{"a": "1"}], 2, True)
LAST = page(1, [{"a": "2"}], 2, False)


@both
@helpers
@pytest.mark.parametrize("before", [[], [FIRST]], ids=["first_page", "later_page"])
def test_a_page_cut_off_in_transit_fails_the_whole_read(
    mode: str, helper: str, before: list[dict[str, Any]]
) -> None:
    replies = [*map(reply, before), reply(LAST if before else FIRST, cut=True)]
    with loopback(replies) as (base, starts):
        with pytest.raises(TransportError):
            call_loopback(mode, base, 0, helper)
    assert starts == ["0", "1"][: len(replies)]


@both
@helpers
def test_a_cut_page_without_a_length_fails_the_whole_read(mode: str, helper: str) -> None:
    with loopback([reply(FIRST), reply(LAST, cut=True, sized=False)]) as (base, starts):
        with pytest.raises(UnexpectedError):
            call_loopback(mode, base, 0, helper)
    assert starts == ["0", "1"]


@both
@helpers
def test_a_retried_page_is_counted_once(mode: str, helper: str) -> None:
    with loopback([reply(FIRST), reply(LAST, cut=True), reply(LAST)]) as (base, starts):
        got = call_loopback(mode, base, 1, helper)
    assert got == ([{"a": "1"}, {"a": "2"}] if helper == "all_rows" else 2)
    assert starts == ["0", "1", "1"]


@both
@helpers
def test_a_malformed_page_is_not_retried(mode: str, helper: str) -> None:
    with loopback([reply(without(FIRST, "total")), reply(FIRST)]) as (base, starts):
        with pytest.raises(UnexpectedError):
            call_loopback(mode, base, 2, helper)
        assert starts == ["0"]


@helpers
async def test_cancelling_a_read_stops_at_the_page_in_flight(helper: str) -> None:
    starts: list[str | None] = []
    waiting = asyncio.Event()

    async def handler(request: httpx.Request) -> httpx.Response:
        starts.append(request.url.params.get("from"))
        if len(starts) == 2:
            waiting.set()
            await asyncio.Event().wait()
        return httpx.Response(200, json=FIRST)

    transport = AsyncRestTransport(OPTIONS, transport=httpx.MockTransport(handler))
    try:
        plane = p.AsyncRestEvidence(transport)
        read = asyncio.ensure_future(getattr(plane, helper)(EVIDENCE_ID, page_size=1))
        await asyncio.wait_for(waiting.wait(), 5)
        read.cancel()
        with pytest.raises(asyncio.CancelledError):
            await read
        assert read.cancelled()
    finally:
        await transport.close()
    assert starts == ["0", "1"]
