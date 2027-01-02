# SPDX-License-Identifier: Apache-2.0
"""Server hints set a lower bound on a retry. They never authorize one."""

from unittest.mock import Mock

import grpc
import httpx
import pytest
from google.rpc import error_details_pb2, status_pb2

from munarium_client import ClientOptions, MunariumError, _retry, _specs
from munarium_client.grpc_transport import sync_core
from munarium_client.rest import SyncRestTransport
from munarium_client.server_api import ServerApiClient


def refusal(slug, delay, quota=None):
    status = status_pb2.Status()
    if delay is not None:
        hint = error_details_pb2.RetryInfo()
        hint.retry_delay.seconds = delay if isinstance(delay, int) else 1
        any_hint = status.details.add()
        any_hint.Pack(hint)
        if delay == "bad":
            any_hint.value = b"\xff"
    status.details.add().Pack(
        error_details_pb2.ErrorInfo(
            reason=slug, domain="mmp.ioka.io", metadata={"quota": quota} if quota else {}
        )
    )
    error = grpc.RpcError()
    error.code = lambda: grpc.StatusCode.RESOURCE_EXHAUSTED
    error.details = lambda: "busy"
    error.trailing_metadata = lambda: (("grpc-status-details-bin", status.SerializeToString()),)
    return error


@pytest.mark.parametrize("transport", ["grpc", "rest"])
@pytest.mark.parametrize(
    "slug,delay,expected",
    [
        ("overloaded", 1, [1]),
        ("overloaded", 10, []),
        ("overloaded", 0, [0.1]),
        ("overloaded", None, [0.1]),
        ("overloaded", "bad", [0.1]),
        ("overloaded", -1, [0.1]),
        ("overloaded", 2**62, [0.1]),
        ("rate-limited", 60, []),
        ("daily-cap-reached", 86400, []),
        ("run-locked", None, []),
    ],
)
@pytest.mark.parametrize(
    "spec",
    [
        _specs.create_version(None, None),
        _specs.head("v"),
        _specs.turn("s", "q", None, None, None),
        _specs.complete("model", "q", None, None, None, None, None),
    ],
    ids=["command", "read", "turn", "provider"],
)
def test_pacing(monkeypatch, transport, slug, delay, expected, spec):
    options = ClientOptions("http://localhost", read_retries=1, request_timeout=3)
    waits = []
    monkeypatch.setattr(_retry, "backoff_seconds", lambda attempt: 0.1)
    monkeypatch.setattr(_retry.time, "sleep", waits.append)
    if spec.retry == "write":
        expected = []
    with pytest.raises(MunariumError) as raised:
        if transport == "grpc":
            core = sync_core(options)
            send = Mock(side_effect=refusal(slug, delay))
            try:
                core.call(send, None, retry_class=spec.retry)
            finally:
                core.channel.close()
        else:
            status = {"overloaded": 503, "run-locked": 409}.get(slug, 429)
            headers = {} if delay is None else {"Retry-After": str(delay)}
            send = Mock(return_value=httpx.Response(status, headers=headers, json={"type": slug}))
            rest = SyncRestTransport(options, transport=httpx.MockTransport(send))
            try:
                rest.run(spec)
            finally:
                rest.close()
    assert waits == expected
    assert send.call_count == 1 + len(expected)
    assert raised.value.slug == slug
    assert raised.value.retry_after == (delay if delay in (0, 1, 10, 60, 86400) else None)


@pytest.mark.parametrize("transport", ["grpc", "rest"])
@pytest.mark.parametrize(
    "quota,delay,expected",
    [
        ("requests_per_minute", 1, [1]),
        ("requests_per_minute", 10, []),
        ("requests_per_minute", None, []),
        ("ingested_bytes_per_day", 1, []),
        ("stored_bytes", 1, []),
        ("unknown", 1, []),
    ],
)
@pytest.mark.parametrize(
    "spec",
    [_specs.create_version(None, None), _specs.head("v"), _specs.turn("s", "q", None, None, None)],
)
def test_quota_pacing(monkeypatch, transport, quota, delay, expected, spec):
    options = ClientOptions("http://localhost", read_retries=1, request_timeout=3)
    waits = []
    monkeypatch.setattr(_retry, "backoff_seconds", lambda attempt: 0.1)
    monkeypatch.setattr(_retry.time, "sleep", waits.append)
    with pytest.raises(MunariumError) as raised:
        if transport == "grpc":
            core = sync_core(options)
            send = Mock(side_effect=refusal("quota-exceeded", delay, quota))
            try:
                core.call(send, None, retry_class=spec.retry)
            finally:
                core.channel.close()
        else:
            headers = {} if delay is None else {"Retry-After": str(delay)}
            problem = {"type": "quota-exceeded", "quota": quota}
            send = Mock(return_value=httpx.Response(429, headers=headers, json=problem))
            rest = SyncRestTransport(options, transport=httpx.MockTransport(send))
            try:
                rest.run(spec)
            finally:
                rest.close()
    if spec.retry == "write":
        expected = []
    assert waits == expected
    assert send.call_count == 1 + len(expected)
    assert raised.value.slug == "quota-exceeded"
    assert raised.value.retry_after == delay


@pytest.mark.parametrize("grpc_transport", [True, False])
def test_bridge_preserves_delay_without_retry(grpc_transport):
    options = ClientOptions("http://localhost", read_retries=2)
    reply = httpx.Response(503, headers={"Retry-After": "1"}, json={"type": "overloaded"})
    send = Mock(
        side_effect=refusal("overloaded", 1) if grpc_transport else None, return_value=reply
    )
    with httpx.Client(transport=httpx.MockTransport(send)) as http:
        api = ServerApiClient(
            options, grpc_transport=grpc_transport, http_client=None if grpc_transport else http
        )
        if grpc_transport:
            api.stub.VersionInfo = send
        try:
            with pytest.raises(MunariumError) as exc:
                api.version_info()
            assert (exc.value.slug, exc.value.retry_after) == ("overloaded", 1)
            assert send.call_count == 1
        finally:
            api.close()
