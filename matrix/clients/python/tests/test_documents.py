# SPDX-License-Identifier: Apache-2.0
"""Document operation routes and status parameters shared by both clients."""

import httpx
import pytest

from munarium_matrix import AsyncMatrixClient, MatrixClient


def handler(request: httpx.Request) -> httpx.Response:
    path = request.url.path
    if path.endswith("/sync"):
        assert request.method == "POST"
        return httpx.Response(
            202, json={"accepted": 1, "jobs": ["job"], "detail": "queued"}
        )
    if path.endswith("/status"):
        assert request.method == "GET"
        assert request.url.params["itemId"] == "folder/a & b.pdf"
        return httpx.Response(
            200, json={"itemId": "folder/a & b.pdf", "assetRef": "docs@1"}
        )
    if path == "/v1/document-denials":
        assert request.method == "GET"
        assert request.url.params["after"] == "a&b"
        assert request.url.params["limit"] == "7"
        return httpx.Response(200, json={"events": [], "next": None})
    if path == "/v1/document-sources/docs/skips":
        assert request.method == "GET"
        assert request.url.params["after"] == "a&b"
        assert request.url.params["limit"] == "7"
        return httpx.Response(
            200,
            json={"items": [{"itemId": "empty.md", "reason": "empty"}], "next": None},
        )
    assert request.method == "POST"
    assert path in (
        "/v1/document-denials/denial/acknowledge",
        "/v1/document-sources/docs/reset-pass",
    )
    return httpx.Response(200, json={"ok": True})


def test_document_routes_sync() -> None:
    with MatrixClient("http://matrix.test") as client:
        client._http.close()
        client._http = httpx.Client(transport=httpx.MockTransport(handler))
        assert client.sync_documents("docs").jobs == ["job"]
        assert (
            client.document_status("docs", "folder/a & b.pdf")["assetRef"] == "docs@1"
        )
        assert client.document_denials(after="a&b", limit=7)["events"] == []
        assert (
            client.document_skips("docs", after="a&b", limit=7)["items"][0]["reason"]
            == "empty"
        )
        assert client.acknowledge_document_denial("denial")["ok"]
        assert client.reset_document_pass("docs")["ok"]


@pytest.mark.asyncio
async def test_document_routes_async() -> None:
    async with AsyncMatrixClient("http://matrix.test") as client:
        await client._http.aclose()
        client._http = httpx.AsyncClient(transport=httpx.MockTransport(handler))
        assert (await client.sync_documents("docs")).jobs == ["job"]
        assert (await client.document_status("docs", "folder/a & b.pdf"))[
            "assetRef"
        ] == "docs@1"
        assert (await client.document_denials(after="a&b", limit=7))["events"] == []
        assert (await client.document_skips("docs", after="a&b", limit=7))["items"][0][
            "reason"
        ] == "empty"
        assert (await client.acknowledge_document_denial("denial"))["ok"]
        assert (await client.reset_document_pass("docs"))["ok"]
