# SPDX-License-Identifier: Apache-2.0
"""A list of issued tokens says whether Server left some out."""

from __future__ import annotations

from concurrent import futures
from types import SimpleNamespace

import grpc
import pytest

from munarium_client import ClientOptions, MunariumClient
from munarium_client import _specs as s
from munarium_client._proto.mmp.v1 import admin_pb2 as pb
from munarium_client._proto.mmp.v1 import admin_pb2_grpc as rpc
from munarium_client.rest_planes import AsyncRestTokens, RestTokens

TOKEN = {
    "jti": "j",
    "uid": "u",
    "access_level": 1,
    "compartments": [],
    "scopes": [],
    "issued_by": "m",
    "issued_at": "a",
    "expires_at": "b",
}


@pytest.mark.parametrize(
    ("field", "cut"), [({"truncated": True}, True), ({"truncated": False}, False), ({}, False)]
)
async def test_rest(field, cut):
    answer = s.list_tokens(None, None).parse({"tokens": [TOKEN], **field})

    async def later(_):
        return answer

    plane = RestTokens(SimpleNamespace(run=lambda _: answer))
    twin = AsyncRestTokens(SimpleNamespace(run=later))
    for found in (plane.list_result(), await twin.list_result()):
        assert found.truncated is cut
        assert [t.jti for t in found.tokens] == ["j"]
    assert plane.list() == await twin.list() == answer.tokens


def test_grpc():
    class Server(rpc.AdminServiceServicer):
        def ListAccessTokens(self, request, context):
            return pb.ListAccessTokensResponse(tokens=[pb.AccessTokenInfo(jti="j")], truncated=True)

    server = grpc.server(futures.ThreadPoolExecutor(max_workers=1))
    rpc.add_AdminServiceServicer_to_server(Server(), server)
    port = server.add_insecure_port("127.0.0.1:0")
    server.start()
    client = MunariumClient.grpc(ClientOptions(f"http://127.0.0.1:{port}"))
    try:
        found = client.tokens.list_result()
        assert found.truncated
        assert [t.jti for t in found.tokens] == ["j"]
        assert client.tokens.list() == found.tokens
    finally:
        client.close()
        server.stop(0).wait()
