# SPDX-License-Identifier: Apache-2.0
"""Query-document helpers share the Matrix control-plane wire shape."""

from __future__ import annotations

import json
import runpy
from datetime import date
from pathlib import Path

import httpx
import pytest

from munarium_matrix import AsyncMatrixClient, MatrixClient, QueryDocument


def example() -> QueryDocument:
    namespace = runpy.run_path(
        str(Path(__file__).parents[1] / "examples" / "query_document.py")
    )
    return namespace["declaration"]()


def handler(request: httpx.Request) -> httpx.Response:
    if request.url.path == "/v1/assets":
        assert request.method == "POST"
        assert request.headers["content-type"] == "text/yaml"
        body = json.loads(request.content)
        assert body["kind"] == "QueryDocument"
        assert body["spec"]["authorizationClass"] == {
            "accessLevel": 0,
            "compartments": [],
        }
        assert body["spec"]["sections"][0]["parameters"]["as_of"] == {"slice": True}
        return httpx.Response(
            200,
            json={
                "asset_ref": "fictional-pipeline-python@1",
                "kind": "QueryDocument",
                "unchanged": False,
            },
        )
    if request.url.path.endswith("/runs"):
        assert request.method == "POST"
        assert json.loads(request.content) == {"slice": "2026-09-30"}
        return httpx.Response(
            200, json={"accepted": 1, "jobs": ["sjb-1"], "detail": "queued"}
        )
    assert request.method == "GET"
    assert request.url.path == "/v1/query-documents/fictional-pipeline-python/slices"
    return httpx.Response(
        200,
        json={
            "slices": [
                {
                    "slice": "2026-09-30",
                    "job_id": "sjb-1",
                    "state": "failed",
                    "refusal": {
                        "class": "invalid",
                        "code": "query_document_slice_changed",
                        "message": "changed",
                    },
                    "path": "reports/example.md",
                    "published": True,
                },
                {
                    "slice": "2026-10-31",
                    "job_id": None,
                    "state": "not_run",
                    "refusal": None,
                    "path": None,
                    "published": False,
                },
            ]
        },
    )


def test_sync_query_document_helpers():
    client = MatrixClient("http://matrix.test")
    client._http = httpx.Client(transport=httpx.MockTransport(handler))
    with client:
        assert client.apply_query_document(example()).kind == "QueryDocument"
        assert client.run_query_document(
            "fictional-pipeline-python", date(2026, 9, 30)
        ).jobs == ["sjb-1"]
        statuses = client.query_document_slices("fictional-pipeline-python")
        status = statuses[0]
        assert status.slice == date(2026, 9, 30)
        assert status.published and status.refusal is not None
        assert status.refusal.code == "query_document_slice_changed"
        assert statuses[1].state == "not_run" and statuses[1].path is None
        with pytest.raises(ValueError):
            client.query_document_slices("../outside")


@pytest.mark.asyncio
async def test_async_query_document_helpers():
    client = AsyncMatrixClient("http://matrix.test")
    client._http = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    async with client:
        assert (await client.apply_query_document(example())).kind == "QueryDocument"
        assert (
            await client.run_query_document(
                "fictional-pipeline-python", date(2026, 9, 30)
            )
        ).jobs == ["sjb-1"]
        assert (await client.query_document_slices("fictional-pipeline-python"))[
            0
        ].published
