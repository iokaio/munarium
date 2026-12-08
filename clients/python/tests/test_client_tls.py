# SPDX-License-Identifier: Apache-2.0
import ssl
from pathlib import Path

import httpx
import pytest

from munarium_client import (
    AsyncMunariumClient,
    AsyncServerApiClient,
    ClientOptions,
    InvalidInputError,
    MunariumClient,
    ServerApiClient,
)
from munarium_client._grpc_common import target_from_endpoint
from munarium_client._tls import _load_ca_bundle
from munarium_client.evidence_package import cli


def test_ca_bundle_accepts_utf8_comments_outside_pem(tmp_path: Path) -> None:
    [certificate, *_] = httpx.create_ssl_context(trust_env=False).get_ca_certs(binary_form=True)
    bundle = tmp_path / "bundle.pem"
    bundle.write_text(
        "# Autorité de certification\n" + ssl.DER_cert_to_PEM_cert(certificate), encoding="utf-8"
    )
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    _load_ca_bundle(context, ClientOptions("https://fixture.test", ca_bundle_file=bundle))
    assert context.get_ca_certs(binary_form=True) == [certificate]


@pytest.mark.parametrize("grpc", [False, True])
def test_evidence_cli_passes_the_bundle_to_the_selected_transport(
    grpc: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    bundle = tmp_path / "bundle.pem"
    output = tmp_path / "out.zip"

    def create(options: ClientOptions, path: Path, **kwargs: object) -> Path:
        assert options.ca_bundle_file == bundle
        assert kwargs["grpc_transport"] is grpc
        return path

    monkeypatch.setattr(cli, "create_package", create)
    args = [
        "create",
        str(output),
        "--endpoint",
        "https://fixture.test:50051",
        "--ca-bundle-file",
        str(bundle),
        "--collection",
        "fixture",
        "--query",
        "test",
    ]
    if grpc:
        args.append("--grpc")
    assert cli.main(args) == 0


@pytest.mark.parametrize("endpoint", ["HTTPS://fixture.test:50051", "fixture.test:50051"])
@pytest.mark.parametrize("contents", [None, "", "invalid PEM"])
@pytest.mark.parametrize("grpc", [False, True])
async def test_tls_endpoints_validate_the_configured_bundle(
    endpoint: str, contents: str | None, grpc: bool, tmp_path: Path
) -> None:
    bundle = tmp_path / "bundle.pem"
    if contents is not None:
        bundle.write_text(contents, encoding="utf-8")
    options = ClientOptions(endpoint, ca_bundle_file=bundle)
    assert target_from_endpoint(endpoint) == ("fixture.test:50051", True)
    for facade in (MunariumClient, AsyncMunariumClient):
        with pytest.raises(InvalidInputError, match="CA bundle"):
            (facade.grpc if grpc else facade.rest)(options)
    for facade in (ServerApiClient, AsyncServerApiClient):
        with pytest.raises(InvalidInputError, match="CA bundle"):
            facade(options, grpc_transport=grpc)


@pytest.mark.parametrize("endpoint", ["http://fixture.test:50051", "HTTP://fixture.test:50051"])
async def test_explicit_http_uses_plaintext_without_loading_the_bundle(
    endpoint: str, tmp_path: Path
) -> None:
    options = ClientOptions(endpoint, ca_bundle_file=tmp_path / "missing.pem")
    assert target_from_endpoint(endpoint) == ("fixture.test:50051", False)
    with MunariumClient.grpc(options), MunariumClient.rest(options):
        pass
    async with AsyncMunariumClient.grpc(options), AsyncMunariumClient.rest(options):
        pass
    for grpc in (False, True):
        sync = ServerApiClient(options, grpc_transport=grpc)
        assert (sync.http is None) == grpc
        sync.close()
        asynchronous = AsyncServerApiClient(options, grpc_transport=grpc)
        assert (asynchronous.http is None) == grpc
        await asynchronous.close()
