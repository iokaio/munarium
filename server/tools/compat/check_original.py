# SPDX-License-Identifier: Apache-2.0
"""Verify one ordinary collection's original after a local restore.

Supply the collection, source, index and SHA-256 from a pre-backup search hit.
Set MUNARIUM_TOKEN for a caller with query access and pass that caller's UID.
This reads the full original over loopback and writes no response to disk.
"""

import argparse
import hashlib
import http.client
import os
import re
import ssl
import sys
from typing import BinaryIO
from urllib.parse import quote, urlencode


class VerificationError(ValueError):
    """The response did not match the pinned original."""


def verify(status: int, body: BinaryIO, expected: str) -> None:
    if status != 200:
        raise VerificationError(f"Expected a full download, got HTTP {status}")
    digest = hashlib.sha256()
    while chunk := body.read(65536):
        digest.update(chunk)
    if digest.hexdigest() != expected:
        raise VerificationError("Original SHA-256 differs from the pin")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8080)
    transport = parser.add_mutually_exclusive_group()
    transport.add_argument("--ca", help="PEM CA bundle for the local Server")
    transport.add_argument("--plaintext", action="store_true", help="Use local HTTP")
    for name in ("uid", "collection", "source", "index", "sha256"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    token = os.environ.get("MUNARIUM_TOKEN")
    if not token:
        parser.error("Set MUNARIUM_TOKEN")
    if not re.fullmatch("[0-9a-f]{64}", args.sha256):
        parser.error("Supply the lowercase SHA-256 from the search hit")
    collection = quote(args.collection, safe="")
    source = quote(args.source, safe="")
    query = urlencode({"index_version": args.index})
    path = f"/v1.2/collections/{collection}/originals/{source}/{args.sha256}?{query}"
    headers = {"Authorization": f"Bearer {token}", "X-Munarium-Uid": args.uid}
    try:
        conn: http.client.HTTPConnection
        if args.plaintext:
            conn = http.client.HTTPConnection("127.0.0.1", args.port, timeout=30)
        else:
            context = ssl.create_default_context(cafile=args.ca)
            conn = http.client.HTTPSConnection("127.0.0.1", args.port, timeout=30, context=context)
        try:
            conn.request("GET", path, headers=headers)
            with conn.getresponse() as response:
                verify(response.status, response, args.sha256)
        finally:
            conn.close()
    except VerificationError as exc:
        print(str(exc), file=sys.stderr)
        return 1
    except (OSError, ValueError, http.client.HTTPException) as exc:
        print(f"Download failed ({type(exc).__name__})", file=sys.stderr)
        return 1
    print("Original matches the pre-backup SHA-256")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
