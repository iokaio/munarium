# SPDX-License-Identifier: Apache-2.0
"""The on-disk v0 manifest and package verification."""

from __future__ import annotations

import hashlib
import json
import re
from collections import Counter
from datetime import datetime
from pathlib import Path
from stat import S_IFMT, S_IFREG
from typing import Annotated, Literal
from zipfile import BadZipFile, ZipFile
from zlib import error as DecompressionError

from pydantic import BaseModel, ConfigDict, Field, ValidationError

MAX_BYTES = 32 * 1024 * 1024
MAX_TABLES = 8
MAX_ROWS = 1000
MANIFEST = "manifest.json"
REQUIRED_FILES = {"evidence.json", "excerpts.txt"}
MEMBER = re.compile(
    r"(?:evidence\.json|excerpts\.txt|report\.docx|tables\.xlsx|summary\.pptx|"
    r"matrix/0[1-8]\.csv)\Z"
)


class EvidencePackageError(ValueError):
    """The export cannot be created from the available data."""


class OfficeExtraRequired(EvidencePackageError):
    """The optional Office libraries could not be imported."""


class _Record(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)


class Parameters(_Record):
    mode: Literal["answer", "search"]
    collections: list[str] = Field(min_length=1, max_length=32)
    effective_on: str | None
    index_version: str | None
    top_k: int | None
    evidence_ids: list[str] = Field(max_length=MAX_TABLES)
    office: bool


class Manifest(_Record):
    version: Literal["v0"]
    generator_version: str = Field(min_length=1)
    server_version: str = Field(min_length=1)
    timestamp: Annotated[str, Field(pattern=r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d{6})?Z$")]
    query: str = Field(min_length=1, max_length=8000)
    parameters: Parameters
    files: dict[str, Annotated[str, Field(pattern=r"^[0-9a-f]{64}$")]]


def json_bytes(value: object) -> bytes:
    return (
        json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False, indent=2) + "\n"
    ).encode("utf-8")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _unique_keys(items: list[tuple[str, object]]) -> dict[str, object]:
    obj: dict[str, object] = {}
    for key, value in items:
        if key in obj:
            raise ValueError("duplicate JSON key")
        obj[key] = value
    return obj


def _verify(archive: ZipFile) -> list[str]:
    entries = archive.infolist()
    if sum(entry.file_size for entry in entries) > MAX_BYTES:
        return ["package exceeds the v0 size limit"]
    counts = Counter(entry.filename for entry in entries)
    if len(entries) != len(counts):
        return ["duplicate ZIP member"]
    if MANIFEST not in counts:
        return ["missing file: manifest.json"]
    if any(
        entry.is_dir() or S_IFMT(entry.external_attr >> 16) not in (0, S_IFREG) for entry in entries
    ):
        return ["non-regular ZIP member"]
    if any(name != MANIFEST and not MEMBER.fullmatch(name) for name in counts):
        return ["extra file: unexpected ZIP member name"]

    try:
        manifest = Manifest.model_validate(
            json.loads(archive.read(MANIFEST).decode("utf-8"), object_pairs_hook=_unique_keys)
        )
        datetime.fromisoformat(manifest.timestamp)
    except (ValidationError, ValueError):
        return ["invalid v0 manifest"]

    expected = set(manifest.files)
    if not all(MEMBER.fullmatch(name) for name in expected) or not REQUIRED_FILES <= expected:
        return ["invalid v0 manifest file list"]
    office_files = {"report.docx", "tables.xlsx", "summary.pptx"}
    if expected & office_files != (office_files if manifest.parameters.office else set()):
        return ["invalid v0 manifest Office file list"]
    observed = counts.keys() - {MANIFEST}
    problems = [f"missing file: {name}" for name in sorted(expected - observed)]
    problems.extend(f"extra file: {name}" for name in sorted(observed - expected))
    for name in sorted(expected & observed):
        try:
            digest = sha256(archive.read(name))
        except (BadZipFile, DecompressionError):
            digest = None
        if digest != manifest.files[name]:
            problems.append(f"modified file: {name}")
    return problems


def verify_package(path: str | Path) -> list[str]:
    """Return any v0 package integrity errors. An empty list means the hashes agree."""
    try:
        with ZipFile(path) as archive:
            return _verify(archive)
    except (BadZipFile, DecompressionError, OSError, RuntimeError, NotImplementedError):
        return ["cannot read evidence package ZIP or member"]
