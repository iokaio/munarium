# SPDX-License-Identifier: Apache-2.0
"""Private CA configuration for SDK-owned transports."""

import os
import ssl
from pathlib import Path
from urllib.parse import urlsplit

import httpx

from ._errors import InvalidInputError
from ._options import ClientOptions


def normalize_endpoint(endpoint: str) -> str:
    scheme, separator, address = endpoint.partition("://")
    if not separator:
        scheme, address = "https", endpoint
    scheme = scheme.lower()
    if scheme not in ("http", "https") or address.startswith("/"):
        raise InvalidInputError("endpoint must use http or https and include a host")
    normalized = f"{scheme}://{address}"
    try:
        if urlsplit(normalized).hostname is None:
            raise ValueError("missing host")
    except ValueError as error:
        raise InvalidInputError("invalid endpoint") from error
    return normalized


def _load_ca_bundle(context: ssl.SSLContext, options: ClientOptions) -> None:
    path = options.ca_bundle_file
    assert path is not None
    try:
        pem = Path(path).read_text(encoding="utf-8")
        inside = False
        certificates = 0
        for line in pem.splitlines():
            if line == "-----BEGIN CERTIFICATE-----" and not inside:
                inside = True
                certificate = [line]
            elif inside:
                certificate.append(line)
                if line == "-----END CERTIFICATE-----":
                    context.load_verify_locations(cadata="\n".join(certificate))
                    certificates += 1
                    inside = False
        if inside or certificates == 0:
            raise ValueError("incomplete or empty CA bundle")
    except (OSError, ValueError) as error:
        raise InvalidInputError("unreadable or invalid PEM CA bundle") from error


def _default_context(*, trust_env: bool = True) -> ssl.SSLContext:
    context = httpx.create_ssl_context(trust_env=trust_env)
    context.load_default_certs(ssl.Purpose.SERVER_AUTH)
    return context


def rest_verify(options: ClientOptions) -> ssl.SSLContext | bool:
    if options.ca_bundle_file is None or normalize_endpoint(options.endpoint).startswith("http://"):
        return True
    context = _default_context()
    _load_ca_bundle(context, options)
    return context


def grpc_roots(options: ClientOptions) -> bytes | None:
    if options.ca_bundle_file is None:
        return None
    # gRPC takes a complete PEM list when a caller supplies custom roots.
    # Include the default OpenSSL/OS trust and the HTTP stack's public roots.
    context = _default_context(trust_env=False)
    default_bundle = os.environ.get("GRPC_DEFAULT_SSL_ROOTS_FILE_PATH")
    if default_bundle:
        context.load_verify_locations(cafile=default_bundle)
    _load_ca_bundle(context, options)
    return b"".join(
        ssl.DER_cert_to_PEM_cert(cert).encode("ascii")
        for cert in context.get_ca_certs(binary_form=True)
    )


_FAILED = "server certificate verification failed"
_HOST = _FAILED + ": the host name does not match"
_AUTHORITY = _FAILED + ": the authority is untrusted"


def wire_detail(error: BaseException) -> str:
    """Follow the local HTTP client's causes, leaving other errors unchanged."""
    cause: BaseException | None = error
    seen = set()
    while cause is not None and id(cause) not in seen:
        seen.add(id(cause))
        if isinstance(cause, ssl.SSLCertVerificationError):
            # OpenSSL X509 verification codes for DNS/IP mismatch and missing trust.
            code = getattr(cause, "verify_code", None)
            if code in (62, 64):
                return _HOST
            if code in (2, 18, 19, 20, 21, 27):
                return _AUTHORITY
            return _FAILED
        cause = cause.__cause__ or cause.__context__
    return str(error)


def grpc_detail(detail: str) -> str:
    """gRPC Core exposes the handshake diagnostic only in its transport status."""
    text = detail.lower()
    if "hostname verification check failed" in text or (
        "peer name " in text and " is not in peer certificate" in text
    ):
        return _HOST
    if "certificate_verify_failed" in text or "certificate verify failed" in text:
        if any(
            reason in text
            for reason in (
                "self signed certificate",
                "self-signed certificate",
                "unable to get local issuer",
                "unable to get issuer certificate",
                "unable to verify the first certificate",
                "certificate not trusted",
            )
        ):
            return _AUTHORITY
        if "hostname mismatch" in text or "ip address mismatch" in text:
            return _HOST
        return _FAILED
    return detail
