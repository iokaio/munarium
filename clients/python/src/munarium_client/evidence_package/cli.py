# SPDX-License-Identifier: Apache-2.0
"""The munarium-evidence console script."""

from __future__ import annotations

import argparse
import os
import sys
from collections.abc import Sequence
from datetime import date, datetime
from pathlib import Path

from .. import ClientOptions, MunariumError, UnexpectedError
from . import EvidencePackageError, create_package, verify_package


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="munarium-evidence")
    command = parser.add_subparsers(dest="command", required=True)
    create = command.add_parser("create", help="export fresh authorized Server results")
    create.add_argument("output", type=Path)
    create.add_argument("--endpoint", required=True)
    create.add_argument("--ca-bundle-file", type=Path, help="PEM CA bundle for HTTPS")
    create.add_argument("--grpc", action="store_true", help="use the named gRPC Server API")
    create.add_argument("--uid", default=os.environ.get("MUNARIUM_UID"))
    create.add_argument("--query", required=True)
    create.add_argument("--collection", action="append", required=True)
    create.add_argument(
        "--mode",
        choices=("answer", "search"),
        default="answer",
        help="answer can invoke a model provider, search only retrieves hits",
    )
    create.add_argument("--effective-on", type=date.fromisoformat)
    create.add_argument("--index-version")
    create.add_argument("--top-k", type=int)
    create.add_argument("--evidence-id", action="append", default=[])
    create.add_argument("--office", action="store_true")
    create.add_argument("--timestamp", type=datetime.fromisoformat)
    verify = command.add_parser("verify", help="check package membership and SHA-256 hashes")
    verify.add_argument("package", type=Path)
    args = parser.parse_args(argv)

    if args.command == "verify":
        issues = verify_package(args.package)
        if issues:
            for issue in issues:
                print(issue, file=sys.stderr)
            return 1
        print("Evidence package verified")
        return 0

    try:
        path = create_package(
            ClientOptions(
                args.endpoint,
                token=os.environ.get("MUNARIUM_TOKEN"),
                uid=args.uid,
                ca_bundle_file=args.ca_bundle_file,
            ),
            args.output,
            query=args.query,
            collections=args.collection,
            mode=args.mode,
            effective_on=args.effective_on,
            index_version=args.index_version,
            top_k=args.top_k,
            evidence_ids=args.evidence_id,
            office=args.office,
            timestamp=args.timestamp,
            grpc_transport=args.grpc,
        )
    except EvidencePackageError as error:
        print(error, file=sys.stderr)
        return 1
    except MunariumError as error:
        reason = type(error).__name__
        if isinstance(error, UnexpectedError) and error.status is not None:
            reason = f"HTTP {error.status}"
        print(f"Server read failed ({reason})", file=sys.stderr)
        return 1
    except OSError as error:
        print(
            f"Could not write the package ({error.strerror or type(error).__name__})",
            file=sys.stderr,
        )
        return 1
    print(path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
