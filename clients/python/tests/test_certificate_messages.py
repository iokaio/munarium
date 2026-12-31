# SPDX-License-Identifier: Apache-2.0
"""Real certificate verification on disposable loopback listeners."""

import ipaddress
import ssl
import threading
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from http.server import BaseHTTPRequestHandler, HTTPServer

import grpc
import pytest
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa

from munarium_client import ClientOptions, MunariumClient, ServerApiClient, TransportError
from munarium_client._proto.mmp.v1 import query_pb2

FAILED = "server certificate verification failed"
AUTHORITY = FAILED + ": the authority is untrusted"
HOST = FAILED + ": the host name does not match"


def identity(directory, address):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, "fixture.invalid")])
    now = datetime.now(UTC)
    cert = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - timedelta(minutes=1))
        .not_valid_after(now + timedelta(hours=1))
        .add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
        .add_extension(
            x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address(address))]), False
        )
        .sign(key, hashes.SHA256())
    )
    bundle, path = directory / "cert.pem", directory / "key.pem"
    bundle.write_bytes(cert.public_bytes(serialization.Encoding.PEM))
    path.write_bytes(
        key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
    )
    return bundle, path


@contextmanager
def listener(rpc, bundle, key, calls):
    if rpc:

        def head(request, context):
            calls.append("head")
            return query_pb2.GetHeadResponse(head_seq=7).SerializeToString()

        with ThreadPoolExecutor(max_workers=1) as pool:
            server = grpc.server(pool)
            server.add_generic_rpc_handlers(
                (
                    grpc.method_handlers_generic_handler(
                        "mmp.v1.QueryService",
                        {"GetHead": grpc.unary_unary_rpc_method_handler(head)},
                    ),
                )
            )
            creds = grpc.ssl_server_credentials(((key.read_bytes(), bundle.read_bytes()),))
            port = server.add_secure_port("127.0.0.1:0", creds)
            server.start()
            try:
                yield port
            finally:
                server.stop(0).wait()
        return

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            calls.append("head")
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{"head_seq":7}')

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(bundle, key)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            thread.join()


@pytest.mark.parametrize("rpc", [False, True])
@pytest.mark.parametrize("failure", [AUTHORITY, HOST, None])
def test_certificate_messages(tmp_path, rpc, failure):
    bundle, key = identity(tmp_path, "127.0.0.2" if failure == HOST else "127.0.0.1")
    calls = []
    with listener(rpc, bundle, key, calls) as port:
        options = ClientOptions(
            f"https://127.0.0.1:{port}",
            read_retries=0,
            request_timeout=5,
            ca_bundle_file=None if failure == AUTHORITY else bundle,
        )
        client = (MunariumClient.grpc if rpc else MunariumClient.rest)(options)
        try:
            if failure is None:
                assert client.query.head("v") == 7
                assert calls == ["head"]
                return
            with pytest.raises(TransportError) as exc:
                client.query.head("v")
            assert str(exc.value) == failure
        finally:
            client.close()
        api = ServerApiClient(options, grpc_transport=rpc)
        try:
            with pytest.raises(TransportError) as exc:
                api.version_info()
            assert str(exc.value) == failure
            assert not calls
        finally:
            api.close()
