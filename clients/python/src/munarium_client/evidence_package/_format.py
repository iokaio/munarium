# SPDX-License-Identifier: Apache-2.0
"""The on-disk v0 manifest and package verification."""

from __future__ import annotations

import hashlib
import json
import re
from collections import Counter
from copy import copy
from datetime import datetime
from pathlib import Path
from stat import S_IFMT, S_IFREG
from struct import error as StructureError
from typing import Annotated, Literal
from zipfile import ZIP_DEFLATED, ZIP_STORED, BadZipFile, ZipFile, ZipInfo
from zlib import error as DecompressionError

from pydantic import BaseModel, ConfigDict, Field, field_validator

MAX_BYTES = 32 * 1024 * 1024
MAX_MANIFEST_BYTES = 1024 * 1024
MAX_TABLES = 8
MAX_ROWS = 1000
MANIFEST = "manifest.json"
REQUIRED_FILES = {"evidence.json", "excerpts.txt"}
MEMBER_PATTERN = (
    r"^(?:evidence\.json|excerpts\.txt|report\.docx|tables\.xlsx|summary\.pptx|"
    r"matrix/0[1-8]\.csv)$"
)
MEMBER = re.compile(MEMBER_PATTERN)
CHUNK_BYTES = 64 * 1024
CORRUPT_MEMBER = (BadZipFile, DecompressionError, EOFError)


class EvidencePackageError(ValueError):
    """The export cannot be created from the available data."""


class OfficeExtraRequired(EvidencePackageError):
    """The optional Office libraries could not be imported."""


class _SizeLimitExceeded(EvidencePackageError):
    """The archive decompressed past the v0 package budget."""


class _Record(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)


class Parameters(_Record):
    mode: Literal["answer", "search"]
    collections: list[Annotated[str, Field(min_length=1)]] = Field(min_length=1, max_length=32)
    effective_on: Annotated[str, Field(pattern=r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$")] | None
    index_version: str | None
    top_k: Annotated[int, Field(ge=1, le=100)] | None
    evidence_ids: list[Annotated[str, Field(min_length=1)]] = Field(max_length=MAX_TABLES)
    office: bool

    def check_mode(self) -> None:
        if self.mode == "search":
            if len(self.collections) != 1 or self.effective_on is not None:
                raise EvidencePackageError("Search mode takes one collection and no effective date")
        elif self.index_version is not None or self.top_k is not None:
            raise EvidencePackageError("An index pin or top_k requires search mode")


class Manifest(_Record):
    version: Literal["v0"]
    generator_version: str = Field(min_length=1)
    server_version: str = Field(min_length=1)
    timestamp: Annotated[
        str,
        Field(
            pattern=r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{6})?Z$",
            json_schema_extra={"format": "date-time"},
        ),
    ]
    query: str = Field(min_length=1, max_length=8000)
    parameters: Parameters
    files: dict[str, Annotated[str, Field(pattern=r"^[0-9a-f]{64}$")]] = Field(
        json_schema_extra={
            "propertyNames": {"pattern": MEMBER_PATTERN, "not": {"pattern": r"[\r\n]"}},
            "required": [*sorted(REQUIRED_FILES)],
        }
    )

    @field_validator("files")
    @classmethod
    def _require_payloads(cls, files: dict[str, str]) -> dict[str, str]:
        if not REQUIRED_FILES <= files.keys() or not all(MEMBER.fullmatch(name) for name in files):
            raise ValueError("manifest has missing or unexpected v0 filenames")
        return files


def json_bytes(value: object) -> bytes:
    return (
        json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False, indent=2) + "\n"
    ).encode("utf-8")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def write_member(archive: ZipFile, name: str, data: bytes) -> None:
    info = ZipInfo(name)
    info.create_system = 3
    archive.writestr(info, data, compress_type=ZIP_DEFLATED, compresslevel=6)


def _unique_keys(items: list[tuple[str, object]]) -> dict[str, object]:
    obj: dict[str, object] = {}
    for key, value in items:
        if key in obj:
            raise ValueError("duplicate JSON key")
        obj[key] = value
    return obj


def _read_member(
    archive: ZipFile, entry: ZipInfo, remaining: int, *, buffer: bytearray | None = None
) -> tuple[int, str]:
    # ZipExtFile normally clips its output to file_size. Use a copy with a
    # ceiling above our own read limit so a forged size cannot hide bytes.
    # The original size is still checked after the stream and its CRC.
    readable = copy(entry)
    readable.file_size = MAX_BYTES + CHUNK_BYTES + 1
    digest = hashlib.sha256()
    total = 0
    with archive.open(readable) as stream:
        while chunk := stream.read(min(CHUNK_BYTES, remaining - total + 1)):
            total += len(chunk)
            if total > remaining:
                raise _SizeLimitExceeded
            digest.update(chunk)
            if buffer is not None:
                buffer.extend(chunk)
    if total != entry.file_size:
        raise BadZipFile("ZIP member length disagrees with the header")
    return total, digest.hexdigest()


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
    if any(
        entry.orig_filename != entry.filename
        or (entry.filename != MANIFEST and not MEMBER.fullmatch(entry.filename))
        for entry in entries
    ):
        return ["extra file: unexpected ZIP member name"]
    if any(entry.compress_type not in (ZIP_STORED, ZIP_DEFLATED) for entry in entries):
        return ["unsupported ZIP compression method"]

    entry = archive.getinfo(MANIFEST)
    if entry.file_size > MAX_MANIFEST_BYTES:
        return ["manifest exceeds the v0 size limit (1 MiB)"]
    payload = bytearray()
    try:
        read, _ = _read_member(archive, entry, MAX_MANIFEST_BYTES, buffer=payload)
    except _SizeLimitExceeded:
        return ["manifest exceeds the v0 size limit (1 MiB)"]
    try:
        manifest = Manifest.model_validate(
            json.loads(payload.decode("utf-8"), object_pairs_hook=_unique_keys)
        )
        datetime.fromisoformat(manifest.timestamp)
        manifest.parameters.check_mode()
    except ValueError:
        return ["invalid v0 manifest"]

    expected = set(manifest.files)
    office_files = {"report.docx", "tables.xlsx", "summary.pptx"}
    if expected & office_files != (office_files if manifest.parameters.office else set()):
        return ["invalid v0 manifest Office file list"]
    observed = counts.keys() - {MANIFEST}
    problems = [f"missing file: {name}" for name in sorted(expected - observed)]
    problems.extend(f"extra file: {name}" for name in sorted(observed - expected))
    for name in sorted(expected & observed):
        try:
            size, digest = _read_member(archive, archive.getinfo(name), MAX_BYTES - read)
        except CORRUPT_MEMBER:
            problems.append(f"modified file: {name}")
            # The stream size is unknown after corruption. Stop using the budget.
            break
        read += size
        if digest != manifest.files[name]:
            problems.append(f"modified file: {name}")
    return problems


def verify_package(path: str | Path) -> list[str]:
    """Return any v0 package integrity errors. An empty list means the hashes agree."""
    try:
        with ZipFile(path) as archive:
            return _verify(archive)
    except _SizeLimitExceeded:
        return ["package exceeds the v0 size limit"]
    except (*CORRUPT_MEMBER, OSError, RuntimeError, StructureError, UnicodeError):
        return ["cannot read evidence package ZIP or member"]
