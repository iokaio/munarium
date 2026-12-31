# SPDX-License-Identifier: Apache-2.0
"""Complete API conformance against the same Server build, without paid calls."""

import base64
import hashlib
import json
import os
import re
import uuid
from dataclasses import replace
from pathlib import Path
from urllib.parse import urlsplit, urlunsplit

import grpc
import pytest

from munarium_client import (
    TARGET_SERVER_VERSION,
    ApiRequest,
    AsyncMunariumClient,
    AsyncServerApiClient,
    ClientOptions,
    MunariumClient,
    ServerApiClient,
)
from munarium_client._errors import (
    ForbiddenError,
    InvalidInputError,
    MunariumError,
    NotFoundError,
    TransportError,
)
from munarium_client._grpc_common import target_from_endpoint
from munarium_client._proto.mmp.v1 import server_api_pb2 as pb
from munarium_client._proto.mmp.v1 import server_api_pb2_grpc as stubs


def options(grpc_transport):
    endpoint = os.environ.get("MUNARIUM_GRPC_URL" if grpc_transport else "MUNARIUM_REST_URL")
    if not endpoint:
        pytest.skip("live Server endpoint is unset")
    return ClientOptions(
        endpoint, token=os.environ.get("MUNARIUM_TOKEN", "devtoken"), uid="api-conformance"
    )


async def check_evidence_table(rw, writer, admin, call, grpc_transport, asynchronous):
    seed = json.loads((Path(__file__).parents[2] / "conformance/evidence-table.json").read_bytes())
    csv = seed["header"] + "".join(f'"{i}"{seed["suffix"]}' for i in range(1001))
    data = csv.encode()
    assert seed["manifest"]["artifact_hash"] == "sha256:" + hashlib.sha256(data).hexdigest()
    request = ApiRequest.json(
        {"manifest": seed["manifest"], "bytes_base64": base64.b64encode(data).decode()}
    )
    sealed = (await call(writer.seal, request)).json()
    assert sealed["state"] == "committed"
    evidence_id = sealed["evidence_id"]
    path = {"evidence_id": evidence_id}

    if grpc_transport:
        # The typed helpers are REST-only. The complete gRPC API carries JSON pages.
        rows = []
        for start in (0, 1000):
            request = ApiRequest(path=path, query=[("from", str(start)), ("limit", "1000")])
            page = (await call(writer.get_rows, request)).json()
            assert page["evidence_id"] == evidence_id
            assert page["from"] == start and page["total"] == 1001
            assert page["has_more"] is (start == 0)
            assert len(page["rows"]) == min(1000, 1001 - start)
            rows.extend(page["rows"])
    else:
        # A fresh uid for each helper keeps earlier reads out of its audit.
        factory = AsyncMunariumClient if asynchronous else MunariumClient
        for count in (False, True):
            uid = f"python-rest-{uuid.uuid4().hex}"
            typed = factory.rest(replace(rw, uid=uid))
            try:
                if count:
                    assert await call(typed.evidence.count_rows, evidence_id) == 1001
                else:
                    rows = await call(typed.evidence.all_rows, evidence_id)
            finally:
                await call(typed.close)
            audit = (await call(admin.get_accesses, ApiRequest(path=path))).json()
            assert sorted(
                entry["row_from"]
                for entry in audit["accesses"]
                if entry["uid"] == uid
                and entry["kind"] == "rows"
                and entry["outcome"] == "ok"
                and entry["row_limit"] == 1000
            ) == [0, 1000]

    assert len(rows) == 1001
    for i, row in enumerate(rows):
        assert row == {"position": str(i), **seed["expected"]}, f"row {i}"


@pytest.mark.parametrize("grpc_transport", [False, True])
@pytest.mark.parametrize("asynchronous", [False, True])
async def test_operator_conformance(grpc_transport, asynchronous):
    rw = options(grpc_transport)
    mgmt = os.environ.get("MUNARIUM_MGMT_TOKEN")
    other = os.environ.get("MUNARIUM_OTHER_MGMT_TOKEN")
    provider = os.environ.get("MUNARIUM_OPERATOR_PROVIDER")
    if not (mgmt and other and provider):
        pytest.skip("requires the operator conformance fixture and both management tokens")
    bundle = os.environ.get("MUNARIUM_TEST_CA_BUNDLE_FILE")
    rw = replace(rw, ca_bundle_file=bundle)
    client_type = AsyncServerApiClient if asynchronous else ServerApiClient

    async def call(method, *args):
        result = method(*args)
        return await result if asynchronous else result

    admin = client_type(replace(rw, token=mgmt), grpc_transport=grpc_transport)
    writer = client_type(rw, grpc_transport=grpc_transport)
    foreign = client_type(replace(rw, token=other), grpc_transport=grpc_transport)
    status_request = ApiRequest(path={"name": provider})
    audit_query = [("operator", "c01-operator"), ("limit", "1")]
    audit_request = ApiRequest(query=audit_query)
    window = [("from", "2000-01-01T00:00:00Z"), ("to", "2000-01-02T00:00:00Z")]
    try:
        assert (await call(admin.version_info)).json()["version"] == TARGET_SERVER_VERSION
        status = (await call(admin.inference_status, status_request)).json()
        assert status["provider_config"] == provider
        assert status["scheme"] == "https" and status["host"] == "127.0.0.1"
        assert status["readiness"]["state"] == "unreachable"
        audit = (await call(admin.console_actions_report, audit_request)).json()
        assert [row["action"] for row in audit["rows"]] == ["token.revoke"]
        assert audit["next_cursor"]
        older = ApiRequest(query=[*audit_query, ("cursor", audit["next_cursor"])])
        second_page = (await call(admin.console_actions_report, older)).json()
        assert [row["action"] for row in second_page["rows"]] == ["token.issue"]
        assert second_page["next_cursor"] is None
        report = (await call(admin.inference_report, ApiRequest(query=window))).json()
        assert (report["from"], report["to"]) == (window[0][1], window[1][1])
        (endpoint,) = report["endpoints"]
        assert endpoint["provider_config"] == provider
        assert endpoint["attempts"] == endpoint["latency_samples"] == 1
        assert endpoint["p50_latency_ms"] == endpoint["p95_latency_ms"] == 17
        with pytest.raises(InvalidInputError):
            await call(admin.console_actions_report, ApiRequest(query=[("limit", "0")]))
        with pytest.raises(NotFoundError):
            await call(foreign.inference_status, status_request)
        for method, request in (
            (writer.inference_status, status_request),
            (writer.console_actions_report, audit_request),
            (writer.inference_report, ApiRequest(query=window)),
        ):
            with pytest.raises(ForbiddenError):
                await call(method, request)

        await check_evidence_table(rw, writer, admin, call, grpc_transport, asynchronous)

        if bundle:
            typed_type = AsyncMunariumClient if asynchronous else MunariumClient
            open_typed = typed_type.grpc if grpc_transport else typed_type.rest
            typed = open_typed(rw)
            try:
                version_id = await call(typed.commands.create_version)
                assert await call(typed.query.head, version_id) == 0
            finally:
                await call(typed.close)

            scheme, address = rw.endpoint.split("://", 1)
            for endpoint in (f"{scheme.upper()}://{address}", address):
                variant = replace(rw, endpoint=endpoint)
                typed = open_typed(variant)
                api = client_type(variant, grpc_transport=grpc_transport)
                try:
                    assert await call(typed.query.head, version_id) == 0
                    assert (await call(api.version_info)).json()["version"] == TARGET_SERVER_VERSION
                finally:
                    await call(typed.close)
                    await call(api.close)

            wrong_host = os.environ["MUNARIUM_TEST_WRONG_TLS_HOST"]
            url = urlsplit(rw.endpoint)
            wrong_endpoint = urlunsplit(url._replace(netloc=f"{wrong_host}:{url.port}"))
            for bad_opts in (
                replace(rw, ca_bundle_file=None),
                replace(rw, endpoint=wrong_endpoint),
            ):
                bad = client_type(bad_opts, grpc_transport=grpc_transport)
                bad_typed = open_typed(replace(bad_opts, read_retries=0))
                try:
                    with pytest.raises(TransportError):
                        await call(bad_typed.query.head, version_id)
                    with pytest.raises(TransportError):
                        await call(bad.version_info)
                finally:
                    await call(bad.close)
                    await call(bad_typed.close)
    finally:
        for client in (admin, writer, foreign):
            await call(client.close)


@pytest.mark.parametrize("grpc_transport", [False, True])
@pytest.mark.parametrize("dims", [64, 768, 4096])
def test_semantic_binding_round_trip(grpc_transport, dims):
    endpoint = os.environ.get("MUNARIUM_SEMANTIC_ENDPOINT")
    if not endpoint:
        pytest.skip("a disposable semantic inference fixture is required")
    writer = ServerApiClient(options(grpc_transport), grpc_transport=grpc_transport)
    mgmt_options = options(grpc_transport)
    mgmt_options.token = os.environ.get("MUNARIUM_MGMT_TOKEN", "devmgmt")
    manager = ServerApiClient(mgmt_options, grpc_transport=grpc_transport)
    name = "api-semantic-" + uuid.uuid4().hex
    model = f"fixture-{dims}"
    try:
        shape = (
            "apiVersion: munarium.ioka.io/v1\nkind: Shape\n"
            "metadata: {name: api-semantic-docs, version: 1}\nspec:\n"
            "  fact:\n    schema: {type: object}\n"
        )
        writer.apply_shape(ApiRequest(body=shape.encode(), content_type="text/yaml"))
        collection = writer.create_collection(
            ApiRequest.json(
                {
                    "name": name,
                    "shape_ref": "api-semantic-docs@1",
                    "access_level": 0,
                    "compartments": [],
                }
            )
        ).json()
        provider = (
            f"apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: {name}}}\n"
            f"spec:\n  provider: openai-compatible\n  endpoint: {endpoint}\n"
            f"  models: {{embed: [{model}]}}\n"
            f"  inference: {{embedDimensions: {dims}, allowTestBackend: true}}\n"
            "  budgets: {dailyTotalTokens: 1000000}\n"
        )
        writer.apply_provider(ApiRequest(body=provider.encode(), content_type="text/yaml"))
        probe = manager.probe_provider(ApiRequest.json({}, path={"name": name})).json()
        assert probe["passed"] and probe["embed_dimensions"] == dims
        path = {"id": collection["id"]}
        binding = {
            "expected_revision": 0,
            "provider_config": name,
            "embedding": {"model": model, "policy": "require"},
        }
        saved = manager.put_inference(ApiRequest.json(binding, path=path)).json()
        read = manager.get_inference(ApiRequest(path=path)).json()
        assert saved["embedding"]["model"] == read["embedding"]["model"] == model
        assert saved["provider_config"] == read["provider_config"] == name
    finally:
        writer.close()
        manager.close()


@pytest.mark.parametrize("grpc_transport", [False, True])
def test_vocabulary_source_identity_and_old_platform_gaps(grpc_transport):
    client = ServerApiClient(options(grpc_transport), grpc_transport=grpc_transport)
    name = "api-" + uuid.uuid4().hex
    try:
        assert client.version_info().json()["version"] == TARGET_SERVER_VERSION
        shape = (
            "apiVersion: munarium.ioka.io/v1\nkind: Shape\n"
            "metadata: {name: api-docs, version: 1}\nspec:\n"
            "  fact:\n    schema: {type: object}\n"
        )
        client.apply_shape(ApiRequest(body=shape.encode(), content_type="text/yaml"))
        collection = client.create_collection(
            ApiRequest.json(
                {"name": name, "shape_ref": "api-docs@1", "access_level": 0, "compartments": []}
            )
        ).json()
        path = {"id": collection["id"]}
        first = client.get_collection_vocabulary(ApiRequest(path=path)).json()
        value = {
            "revision": first["revision"],
            "enabled": True,
            "auto_generate": False,
            "sampling": None,
            "groups": [["purchase order", "procurement request"]],
        }
        saved = client.replace_collection_vocabulary(ApiRequest.json(value, path=path)).json()
        assert saved["groups"] == value["groups"]
        assert saved["auto_generate"] is False
        with pytest.raises(InvalidInputError):
            client.replace_collection_vocabulary(ApiRequest.json(value, path=path))
        off = client.update_collection_vocabulary(
            ApiRequest.json({"revision": saved["revision"], "enabled": False}, path=path)
        ).json()
        assert off["enabled"] is False
        assert (
            client.get_vocabulary_revision(ApiRequest(path=path)).json()["revision"]
            == off["revision"]
        )
        # Neither a revoked collection nor a made-up sample may reach a model.
        with pytest.raises(MunariumError):
            client.refresh_collection_vocabulary(
                ApiRequest.json(
                    {"revision": off["revision"], "source_ids": ["src-absent"]}, path=path
                )
            )
        text = b"A purchase order requires supervisor approval."
        filename = name + "/ordering.txt"
        source = client.ingest_file(
            ApiRequest.json(
                {
                    "filename": filename,
                    "media_type": "text/plain",
                    "content_base64": base64.b64encode(text).decode(),
                    "collections": [name],
                }
            )
        ).json()
        metadata = client.get_source(ApiRequest(path={"source_id": source["source_id"]})).json()
        assert metadata["filename"] == filename
        assert source["sha256"] == hashlib.sha256(text).hexdigest()
        assert "content_base64" not in metadata
        # Missing-source errors retain their typed category on the new gRPC surface.
        with pytest.raises(NotFoundError):
            client.get_source(ApiRequest(path={"source_id": "src-absent"}))
        # Streaming is an actual RPC, not UNIMPLEMENTED, including typed initial errors.
        with pytest.raises(MunariumError):
            list(
                client.turn_stream(
                    ApiRequest.json(
                        {"question": "fixture", "retrieval_only": True}, path={"id": "ses-absent"}
                    )
                )
            )
    finally:
        client.close()


@pytest.mark.asyncio
@pytest.mark.parametrize("grpc_transport", [False, True])
async def test_async_complete_surface_reads(grpc_transport):
    client = AsyncServerApiClient(options(grpc_transport), grpc_transport=grpc_transport)
    try:
        assert (await client.version_info()).json()["version"] == TARGET_SERVER_VERSION
        assert "sampling" in (await client.get_vocabulary_settings()).json()
    finally:
        await client.close()


def test_every_documented_operation_has_a_served_rpc():
    config = options(True)
    target, tls = target_from_endpoint(config.endpoint)
    channel = (
        grpc.secure_channel(target, grpc.ssl_channel_credentials())
        if tls
        else grpc.insecure_channel(target)
    )
    stub = stubs.ServerApiServiceStub(channel)
    catalog = json.loads((Path(__file__).resolve().parents[2] / "server-api.json").read_text())
    try:
        for op in catalog["operations"]:
            request = pb.ServerApiRequest(
                body=b"{}",
                path_parameters={key: "absent" for key in re.findall(r"\{([^}]+)\}", op["path"])},
            )
            try:
                response = getattr(stub, op["rpc"])(
                    request,
                    metadata=(
                        ("authorization", "Bearer invalid"),
                        ("munarium-uid", "api-conformance"),
                    ),
                    timeout=10,
                )
                if op["streaming"]:
                    list(response)
            except grpc.RpcError as error:
                assert error.code() != grpc.StatusCode.UNIMPLEMENTED, op["rpc"]
    finally:
        channel.close()
