# SPDX-License-Identifier: Apache-2.0
import json

import httpx
import pytest

from munarium_client import (
    ApiRequest,
    ApiResponse,
    AsyncServerApiClient,
    ClientOptions,
    ServerApiClient,
)
from munarium_client._errors import InvalidInputError, NotFoundError, ProviderError, UnexpectedError


def test_review_route_and_missing_subject_are_distinct():
    def handler(request):
        if request.method == "POST":
            assert request.url.path == "/v1/reviews/flag-1"
            assert request.headers["idempotency-key"] == "take"
            assert json.loads(request.content) == {"action": "assign", "expected_head": 0}
            return httpx.Response(404, json={"type": "https://munarium.ioka.io/problems/not-found"})
        return httpx.Response(404)

    with httpx.Client(transport=httpx.MockTransport(handler)) as http:
        client = ServerApiClient(ClientOptions("http://fixture.invalid"), http_client=http)
        with pytest.raises(UnexpectedError, match="Server does not provide this route"):
            client.list_reviews()
        request = ApiRequest.json({"action": "assign", "expected_head": 0}, path={"id": "flag-1"})
        request.idempotency_key = "take"
        with pytest.raises(NotFoundError):
            client.change_review(request)


def test_report_pages_preserve_filters_on_both_transports():
    response = ApiResponse(200, "application/json", b'{"next_cursor":"a_B-2"}')
    start = ApiRequest(query=[("window", "1h")]).with_report_page(1, "old")
    page = start.with_report_page(1000, response.next_report_cursor())
    assert page.uri("/v1/reports/endpoints") == (
        "/v1/reports/endpoints?window=1h&limit=1000&cursor=a_B-2"
    )
    assert [(p.name, p.value) for p in page.proto().query_parameters] == page.query
    assert start.query[-1] == ("cursor", "old")
    assert page.with_report_page(20).query == [("window", "1h"), ("limit", "20")]
    assert ApiResponse(200, "application/json", b"{}").next_report_cursor() is None
    with pytest.raises(InvalidInputError):
        ApiResponse(200, "application/json", b'{"next_cursor":4}').next_report_cursor()


def test_missing_route_is_distinct_from_missing_target():
    def handler(request):
        if request.method == "POST":
            assert request.headers["idempotency-key"] == "retry"
            return httpx.Response(404, json={"type": "https://munarium.ioka.io/problems/not-found"})
        return httpx.Response(404)

    with httpx.Client(transport=httpx.MockTransport(handler)) as http:
        client = ServerApiClient(ClientOptions("http://fixture.invalid"), http_client=http)
        with pytest.raises(UnexpectedError, match="Server does not provide this route"):
            client.list_answer_feedback()
        request = ApiRequest.json({"session_id": "s", "ordinal": 1, "category": "wrong"})
        request.idempotency_key = "retry"
        with pytest.raises(NotFoundError):
            client.create_answer_feedback(request)


@pytest.mark.asyncio
async def test_async_missing_proposal_route():
    async with httpx.AsyncClient(
        transport=httpx.MockTransport(lambda _: httpx.Response(404))
    ) as http:
        client = AsyncServerApiClient(ClientOptions("http://fixture.invalid"), http_client=http)
        with pytest.raises(UnexpectedError, match="Server does not provide this route"):
            await client.list_vocabulary_proposals()


def test_complete_api_preserves_null_large_integers_and_encodes_path():
    seen = []

    def handler(request):
        seen.append(request)
        return httpx.Response(200, json={"revision": 9007199254740993, "auto_generate": None})

    client = ServerApiClient(ClientOptions("http://fixture.invalid", token="test", uid="tester"))
    client.http.close()
    client.http = httpx.Client(transport=httpx.MockTransport(handler))
    try:
        response = client.replace_collection_vocabulary(
            ApiRequest.json(
                {"revision": 9007199254740993, "auto_generate": None}, path={"id": "a/b?x=1"}
            )
        )
        assert response.json() == {"revision": 9007199254740993, "auto_generate": None}
        assert seen[0].url.raw_path == b"/v1.2/collections/a%2Fb%3Fx%3D1/vocabulary"
        assert json.loads(seen[0].content)["auto_generate"] is None
        assert seen[0].headers["x-munarium-uid"] == "tester"
        assert seen[0].headers["authorization"] == "Bearer test"
    finally:
        client.close()


def test_paid_call_is_not_replayed_and_keeps_typed_problem():
    calls = []

    def handler(request):
        calls.append(request)
        return httpx.Response(
            502,
            json={
                "type": "https://munarium.ioka.io/problems/provider-error",
                "detail": "provider unavailable",
            },
        )

    client = ServerApiClient(ClientOptions("http://fixture.invalid", read_retries=5))
    client.http.close()
    client.http = httpx.Client(transport=httpx.MockTransport(handler))
    try:
        # Use the registry's actual provider slug; an upstream failure cannot
        # cause a second completion and charge.
        with pytest.raises(ProviderError):
            client.compose_answer(ApiRequest.json({"question": "fixture", "sources": []}))
        assert len(calls) == 1
    finally:
        client.close()


@pytest.mark.asyncio
async def test_async_api_uses_same_revision_and_disable_payload():
    async def handler(request):
        assert json.loads(request.content) == {"revision": 7, "enabled": False}
        return httpx.Response(200, json={"revision": 8, "enabled": False})

    client = AsyncServerApiClient(ClientOptions("http://fixture.invalid"))
    await client.http.aclose()
    client.http = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    try:
        result = await client.update_collection_vocabulary(
            ApiRequest.json({"revision": 7, "enabled": False}, path={"id": "fixture"})
        )
        assert result.json()["revision"] == 8
    finally:
        await client.close()


def test_caller_cannot_replace_credentials_through_source_headers():
    client = ServerApiClient(ClientOptions("http://fixture.invalid", token="private"))
    try:
        with pytest.raises(InvalidInputError):
            client.get_vocabulary_settings(ApiRequest(source_headers={"authorization": "other"}))
    finally:
        client.close()


def test_borrowed_transport_remains_usable_after_client_close():
    with httpx.Client(
        transport=httpx.MockTransport(lambda _: httpx.Response(200, json={}))
    ) as http:
        client = ServerApiClient(ClientOptions("https://fixture.invalid"), http_client=http)
        client.close()
        assert not http.is_closed
        assert http.get("https://fixture.invalid").status_code == 200
        with pytest.raises(InvalidInputError):
            ServerApiClient(
                ClientOptions("https://fixture.invalid"), grpc_transport=True, http_client=http
            )


@pytest.mark.asyncio
async def test_async_borrowed_transport_remains_usable_after_client_close():
    async with httpx.AsyncClient(
        transport=httpx.MockTransport(lambda _: httpx.Response(200, json={}))
    ) as http:
        client = AsyncServerApiClient(ClientOptions("https://fixture.invalid"), http_client=http)
        await client.close()
        assert not http.is_closed
        assert (await http.get("https://fixture.invalid")).status_code == 200
