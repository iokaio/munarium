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
