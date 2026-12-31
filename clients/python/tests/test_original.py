# SPDX-License-Identifier: Apache-2.0
import hashlib
from concurrent import futures

import grpc
import httpx
import pytest

from munarium_client import ApiRequest, AsyncServerApiClient, ClientOptions, ServerApiClient
from munarium_client._errors import TransportError
from munarium_client._proto.mmp.v1 import server_api_pb2 as pb
from munarium_client._proto.mmp.v1 import server_api_pb2_grpc as rpc

DATA = b"document"
SHA = hashlib.sha256(DATA).hexdigest()


def request(part=False):
    req = ApiRequest(
        path={"id": "manual", "source_id": "src-1", "sha256": SHA},
        query=[("index_version", "iv-1")],
    )
    if part:
        req.query.append(("range", "bytes=1-3"))
    return req


def response(body, expected=DATA, status=200):
    return httpx.Response(
        status,
        content=body,
        headers={
            "content-length": str(len(expected)),
            "x-content-sha256": hashlib.sha256(expected).hexdigest(),
        },
    )


@pytest.mark.parametrize("part", [False, True])
def test_original_stream(part):
    data = DATA[1:4] if part else DATA
    with httpx.Client(
        transport=httpx.MockTransport(lambda req: response(data, data, 206 if part else 200))
    ) as http:
        client = ServerApiClient(ClientOptions("http://fixture.invalid"), http_client=http)
        assert b"".join(p.body for p in client.download_original(request(part))) == data


@pytest.mark.parametrize(
    "reply",
    [
        response(b"doc"),
        response(b"Document"),
        response(b"replaced", b"replaced"),
        httpx.Response(404),
    ],
)
def test_original_requires_verified_end(reply):
    with httpx.Client(transport=httpx.MockTransport(lambda req: reply)) as http:
        client = ServerApiClient(ClientOptions("http://fixture.invalid"), http_client=http)
        with pytest.raises(
            TransportError, match="older Server" if reply.status_code == 404 else "original"
        ):
            list(client.download_original(request()))


async def test_original_async_early_end():
    async with httpx.AsyncClient(transport=httpx.MockTransport(lambda req: response(b""))) as http:
        client = AsyncServerApiClient(ClientOptions("http://fixture.invalid"), http_client=http)
        with pytest.raises(TransportError, match="original"):
            async for _ in client.download_original(request()):
                pass


@pytest.fixture
def original_grpc():
    class Server(rpc.ServerApiServiceServicer):
        def DownloadOriginal(self, req, context):
            if req.path_parameters["id"] == "old":
                context.abort(grpc.StatusCode.UNIMPLEMENTED, "no such method")
            context.send_initial_metadata(
                (("x-content-length", str(len(DATA))), ("x-content-sha256", SHA))
            )
            yield pb.ServerApiResponse(status=200, body=DATA[:2])
            if req.path_parameters["id"] != "short":
                yield pb.ServerApiResponse(status=200, body=DATA[2:])

    server = grpc.server(futures.ThreadPoolExecutor(max_workers=1))
    rpc.add_ServerApiServiceServicer_to_server(Server(), server)
    port = server.add_insecure_port("127.0.0.1:0")
    server.start()
    try:
        yield ClientOptions(f"http://127.0.0.1:{port}")
    finally:
        server.stop(0).wait()


def test_original_rpc_verifies_terminal_metadata(original_grpc):
    client = ServerApiClient(original_grpc, grpc_transport=True)
    try:
        req = request()
        assert b"".join(p.body for p in client.download_original(req)) == DATA
        req.path["id"] = "short"
        with pytest.raises(TransportError, match="incomplete original"):
            list(client.download_original(req))
        req.path["id"] = "old"
        with pytest.raises(TransportError, match="older Server"):
            list(client.download_original(req))
    finally:
        client.close()


async def test_original_async_rpc(original_grpc):
    client = AsyncServerApiClient(original_grpc, grpc_transport=True)
    try:
        assert b"".join([p.body async for p in client.download_original(request())]) == DATA
    finally:
        await client.close()
