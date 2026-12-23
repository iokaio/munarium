# SPDX-License-Identifier: Apache-2.0
"""Check real TLS handshakes for both Python transports."""

import shutil
import ssl
import subprocess
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread

import pytest

from munarium_matrix import AsyncMatrixClient, MatrixClient, MatrixError


class VersionHandler(BaseHTTPRequestHandler):
    def do_GET(self) -> None:
        assert self.path == "/version"
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"version":"1.6.0","role":"all","contract_version":"0.1.0"}')


@pytest.fixture
def tls_server(tmp_path: Path) -> Iterator[tuple[int, Path]]:
    openssl = shutil.which("openssl")
    if openssl is None:
        git = shutil.which("git")
        if git:
            candidate = Path(git).resolve().parents[1] / "usr/bin/openssl.exe"
            if candidate.is_file():
                openssl = str(candidate)
    assert openssl, "The TLS tests require the openssl command"

    def run(*args: str) -> None:
        subprocess.run([openssl, *args], cwd=tmp_path, capture_output=True, check=True)

    run(
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-days",
        "1",
        "-subj",
        "/CN=Matrix test root",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-addext",
        "keyUsage=critical,keyCertSign,cRLSign",
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
    )
    run(
        "req",
        "-new",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=localhost",
        "-keyout",
        "leaf.key",
        "-out",
        "leaf.csr",
    )
    (tmp_path / "leaf.ext").write_text(
        "subjectAltName=DNS:localhost\nextendedKeyUsage=serverAuth\n", encoding="ascii"
    )
    run(
        "x509",
        "-req",
        "-in",
        "leaf.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "1",
        "-extfile",
        "leaf.ext",
        "-out",
        "leaf.pem",
    )
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(tmp_path / "leaf.pem", tmp_path / "leaf.key")
    with ThreadingHTTPServer(("127.0.0.1", 0), VersionHandler) as server:
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield server.server_port, tmp_path / "ca.pem"
        finally:
            server.shutdown()
            thread.join()


def test_sync_ca_bundle(tls_server: tuple[int, Path]) -> None:
    port, bundle = tls_server
    with (
        MatrixClient(f"https://localhost:{port}") as client,
        pytest.raises(MatrixError, match="CERTIFICATE_VERIFY_FAILED"),
    ):
        client.version()
    with MatrixClient(f"https://localhost:{port}", ca_bundle_file=bundle) as client:
        assert client.version().version == "1.6.0"
    with (
        MatrixClient(f"https://127.0.0.1:{port}", ca_bundle_file=bundle) as client,
        pytest.raises(MatrixError, match="CERTIFICATE_VERIFY_FAILED"),
    ):
        client.version()


async def test_async_ca_bundle(tls_server: tuple[int, Path]) -> None:
    port, bundle = tls_server
    async with AsyncMatrixClient(f"https://localhost:{port}") as client:
        with pytest.raises(MatrixError, match="CERTIFICATE_VERIFY_FAILED"):
            await client.version()
    async with AsyncMatrixClient(
        f"https://localhost:{port}", ca_bundle_file=bundle
    ) as client:
        assert (await client.version()).version == "1.6.0"
    async with AsyncMatrixClient(
        f"https://127.0.0.1:{port}", ca_bundle_file=bundle
    ) as client:
        with pytest.raises(MatrixError, match="CERTIFICATE_VERIFY_FAILED"):
            await client.version()
