# SPDX-License-Identifier: Apache-2.0
"""Build and verify experimental v0 evidence packages."""

from __future__ import annotations

import json
import os
from collections.abc import Sequence
from datetime import UTC, date, datetime
from importlib.metadata import version
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import Any
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

from pydantic import ValidationError

from .. import ClientOptions, ServerApiClient
from ._format import (
    MANIFEST,
    MAX_BYTES,
    EvidencePackageError,
    Manifest,
    OfficeExtraRequired,
    Parameters,
    json_bytes,
    sha256,
    verify_package,
)
from ._office import office_modules, render_office
from ._reads import Table, evidence_json, read_evidence, read_table

__all__ = ["EvidencePackageError", "OfficeExtraRequired", "create_package", "verify_package"]


def _check_token(token: str | None, files: Sequence[bytes]) -> None:
    if token:
        needles = {
            token.encode("utf-8"),
            json.dumps(token, ensure_ascii=False)[1:-1].encode("utf-8"),
        }
        if any(needle in data for data in files for needle in needles):
            raise EvidencePackageError("Export data contains the configured bearer token")


def _publish(destination: Path, files: dict[str, bytes]) -> None:
    if sum(map(len, files.values())) > MAX_BYTES:
        raise EvidencePackageError("Evidence package exceeds the v0 size limit (32 MiB)")
    with TemporaryDirectory(dir=destination.parent) as temp:
        pending = Path(temp) / "package.zip"
        descriptor = os.open(pending, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, "wb") as stream, ZipFile(stream, "w") as archive:
            for name, data in sorted(files.items()):
                archive.writestr(ZipInfo(name), data, compress_type=ZIP_DEFLATED, compresslevel=6)
        # Publish only the complete ZIP and fail atomically if the name is taken.
        os.link(pending, destination)


def create_package(
    options: ClientOptions,
    destination: str | Path,
    *,
    query: str,
    collections: Sequence[str],
    mode: str = "answer",
    effective_on: date | None = None,
    index_version: str | None = None,
    top_k: int | None = None,
    evidence_ids: Sequence[str] = (),
    office: bool = False,
    timestamp: datetime | None = None,
    grpc_transport: bool = False,
) -> Path:
    """Export fresh Server reads with one caller's credentials to a new ZIP.

    Answer mode runs a governed collection query, which may invoke a provider.
    Search mode reads one collection and can pin its index. Each explicit
    evidence ID is independently authorized by the Server. Supply a UTC or
    offset-aware timestamp for reproducible builds over identical results.
    """
    instant = timestamp if timestamp is not None else datetime.now(UTC)
    if instant.utcoffset() is None:
        raise EvidencePackageError("Timestamp must include a UTC offset")
    instant = instant.astimezone(UTC)
    if not query.strip() or len(query.encode("utf-8")) > 8000:
        raise EvidencePackageError("Query must contain 1 to 8000 UTF-8 bytes")
    try:
        params = Parameters.model_validate(
            {
                "mode": mode,
                "collections": list(collections),
                "effective_on": effective_on.isoformat() if effective_on is not None else None,
                "index_version": index_version,
                "top_k": top_k,
                "evidence_ids": sorted(set(evidence_ids)),
                "office": office,
            }
        )
    except ValidationError:
        raise EvidencePackageError("Invalid evidence export parameters") from None
    if any(not name.strip() for name in (*params.collections, *params.evidence_ids)):
        raise EvidencePackageError("Collection names and evidence IDs must be nonempty")
    if params.mode == "search":
        if len(params.collections) != 1 or effective_on is not None:
            raise EvidencePackageError("Search mode takes one collection and no effective date")
        if top_k is not None and not 1 <= top_k <= 100:
            raise EvidencePackageError("Search top_k must be between 1 and 100")
    elif index_version is not None or top_k is not None:
        raise EvidencePackageError("An index pin or top_k requires search mode")
    generator_version = version("munarium-client")
    stamp = instant.isoformat().replace("+00:00", "Z")
    _check_token(
        options.token, [json_bytes([query, params.model_dump(), stamp, generator_version])]
    )
    output = Path(destination)
    if output.exists() or output.is_symlink():
        raise FileExistsError(f"evidence package already exists: {output}")
    if not output.parent.is_dir():
        raise FileNotFoundError(
            f"evidence package parent directory does not exist: {output.parent}"
        )
    modules = office_modules() if office else None

    files: dict[str, bytes] = {}
    tables: list[Table] = []
    api = ServerApiClient(options, grpc_transport=grpc_transport)
    try:
        server_version = api.version_info().json()["version"]
        if not isinstance(server_version, str) or not server_version:
            raise EvidencePackageError("Server did not report its version")
        evidence = read_evidence(api, query, params)
        for number, evidence_id in enumerate(params.evidence_ids, 1):
            table, data = read_table(api, evidence_id)
            if data is not None:
                table.csv_file = f"matrix/{number:02}.csv"
                files[table.csv_file] = data
            tables.append(table)
        files.update(
            {
                "evidence.json": json_bytes(evidence_json(evidence, tables)),
                "excerpts.txt": evidence.excerpts().encode("utf-8"),
            }
        )
        manifest_args: dict[str, Any] = {
            "version": "v0",
            "generator_version": generator_version,
            "server_version": server_version,
            "timestamp": stamp,
            "query": query,
        }
        _check_token(options.token, [*files.values(), json_bytes(manifest_args)])
    except (KeyError, TypeError, ValidationError, json.JSONDecodeError, UnicodeError):
        raise EvidencePackageError("Server returned invalid evidence package data") from None
    finally:
        api.close()

    if modules is not None:
        files.update(render_office(modules, evidence, tables, instant))
    manifest = Manifest(
        **manifest_args,
        parameters=params,
        files={name: sha256(data) for name, data in files.items()},
    )
    files[MANIFEST] = json_bytes(manifest.model_dump())
    _publish(output, files)
    return output
