# SPDX-License-Identifier: Apache-2.0
"""Private CA configuration for SDK-owned transports."""

import os
import ssl

import httpx

from ._options import ClientOptions


def _default_context(*, trust_env: bool = True) -> ssl.SSLContext:
    context = httpx.create_ssl_context(trust_env=trust_env)
    context.load_default_certs(ssl.Purpose.SERVER_AUTH)
    return context


def rest_verify(options: ClientOptions) -> ssl.SSLContext | bool:
    if options.ca_bundle_file is None or not options.endpoint.lower().startswith("https://"):
        return True
    context = _default_context()
    context.load_verify_locations(cafile=options.ca_bundle_file)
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
    context.load_verify_locations(cafile=options.ca_bundle_file)
    return b"".join(
        ssl.DER_cert_to_PEM_cert(cert).encode("ascii")
        for cert in context.get_ca_certs(binary_form=True)
    )
