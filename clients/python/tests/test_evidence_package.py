# SPDX-License-Identifier: Apache-2.0
"""WP6 package receipts through the public SDK with a fictional Server."""

from __future__ import annotations

import errno
import hashlib
import json
import subprocess
import sys
from datetime import datetime
from importlib.metadata import PackageNotFoundError
from importlib.resources import files
from io import BytesIO
from stat import S_IFLNK
from struct import pack_into
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo
from zlib import crc32

import httpx
import pytest

from munarium_client import ClientOptions, UnexpectedError, evidence_package
from munarium_client.evidence_package import (
    EvidencePackageError,
    _format,
    _office,
    _output,
    create_package,
    verify_package,
)
from munarium_client.evidence_package._format import Manifest
from munarium_client.evidence_package._reads import Citation, Evidence, Table
from munarium_client.evidence_package.cli import main
from munarium_client.server_api import ServerApiClient

TOKEN = "fictional bearer used in offline WP6 tests"
OPTIONS = ClientOptions("https://server.invalid", token=TOKEN, uid="reader")
STAMP = datetime.fromisoformat("2026-12-04T10:30:05-07:00")
QUERY = "What is the launch window?"
QUOTE = "The launch window starts in “Zürich”."
LOCATOR = {"unit": "paragraph", "numbers": [5], "character_start": 40, "character_length": 110}
SOURCE = {
    "id": "p1",
    "collection_id": "manuals-id",
    "collection_name": "manuals",
    "index_version": "pinned-1",
    "source_id": "doc-1",
    "source_path": "Launch guide.docx",
    "source_content_hash": "b" * 64,
    "chunk_id": "doc-1#2",
    "metadata": {"location": LOCATOR, "unused": TOKEN},
}
CSV = (
    '"amount","note","optional"\n"123456789012345678.0100","=1+1",\n"0.0000","Zürich, ""yes""",""\n'
).encode()


class FictionalServer:
    def __init__(self) -> None:
        self.requests: list[httpx.Request] = []
        self.checked = {
            "content": {
                "status": "review",
                "answer": "Review the launch window.",
                "citations": [{"id": "p1", "quote": QUOTE}, {"id": "p2", "quote": "Date pending."}],
            },
            "references": [
                SOURCE,
                SOURCE | {"id": "p2", "metadata": None},
            ],
            "effective_on": "2026-12-03",
            "governance_revisions": {"manuals-id": 8},
            "debug_headers": {"authorization": TOKEN},
        }
        self.table = {
            "evidence_id": "ev-1",
            "canon": "canon@1",
            "contract_version": "1.0.0",
            "tenant": "fictional-tenant",
            "kind": "table",
            "media_type": "text/csv; charset=utf-8",
            "bytes_len": len(CSV),
            "artifact_hash": "sha256:" + hashlib.sha256(CSV).hexdigest(),
            "logical_result_hash": "sha256:" + "a" * 64,
            "schema": {
                "columns": [
                    {"id": "a", "name": "amount", "type": "decimal", "scale": 4, "nullable": False},
                    {"id": "b", "name": "note", "type": "string", "nullable": False},
                    {"id": "c", "name": "optional", "type": "string", "nullable": True},
                ]
            },
            "source": {"source_id": "source-1", "source_version": 2, "adapter": "landing"},
            "versions": {"query_contract": "contract@2"},
            "identity": {"rows": 2, "row_id_rule": "position", "order_by": ["a"]},
            "completeness": {"truncated": True, "declared_max_rows": 2},
            "redaction": {"denied_columns": ["internal_notes"], "masked": True},
            "authorization_class": {"access_level": 2, "compartments": ["launch"]},
            "execution": {"started_at": "2026-12-03T15:00:00Z", "effective_principal": TOKEN},
            "snapshot_vector": [{"source_id": "source-1", "replay_level": "sealed_result"}],
        }
        self.rows = {
            "evidence_id": "ev-1",
            "from": 0,
            "total": 2,
            "has_more": False,
            "rows": [
                {"amount": "123456789012345678.0100", "note": "=1+1", "optional": ""},
                {"amount": "0.0000", "note": 'Zürich, "yes"', "optional": ""},
            ],
        }

    def __call__(self, request: httpx.Request) -> httpx.Response:
        self.requests.append(request)
        assert request.headers["authorization"] == f"Bearer {TOKEN}"
        assert request.headers["x-munarium-uid"] == "reader"
        route = request.url.path
        if route == "/version":
            return httpx.Response(200, json={"name": "munarium", "version": "1.6.0"})
        if route == "/v1.2/query":
            assert request.method == "POST"
            assert json.loads(request.content)["collections"] == ["manuals"]
            return httpx.Response(200, json=self.checked)
        if route == "/v1.2/search":
            assert json.loads(request.content) == {
                "query": QUERY,
                "collection": "manuals",
                "index_version": "pinned-1",
                "top_k": 3,
            }
            return httpx.Response(
                200,
                json={
                    "hits": [SOURCE | {"text": QUOTE, "score": 1.0}],
                    "envelope": {
                        "chunk_ids": ["doc-1#2"],
                        "source_ids": ["doc-1"],
                        "source_paths": ["Launch guide.docx"],
                        "source_content_hashes": ["b" * 64],
                        "index_version": "pinned-1",
                        "event_watermark": 17,
                    },
                    "vocabulary_revision": 7,
                },
            )
        if route == "/v1/evidence/ev-1":
            return httpx.Response(200, json=self.table)
        if route == "/v1/evidence/ev-1/rows":
            assert dict(request.url.params) == {"from": "0", "limit": "1000"}
            return httpx.Response(200, json=self.rows)
        if route == "/v1/evidence/ev-blocked":
            return httpx.Response(403, json={"type": "https://server.invalid/evidence-forbidden"})
        pytest.fail(f"Unexpected request to {route}")


@pytest.fixture
def server(monkeypatch):
    server = FictionalServer()
    with httpx.Client(transport=httpx.MockTransport(server)) as client:
        monkeypatch.setattr(
            evidence_package,
            "ServerApiClient",
            lambda options, **kwargs: ServerApiClient(options, http_client=client, **kwargs),
        )
        yield server


def export(path, **options):
    return create_package(
        OPTIONS, path, query=QUERY, collections=["manuals"], timestamp=STAMP, **options
    )


def members(path):
    with ZipFile(path) as archive:
        return {name: archive.read(name) for name in archive.namelist()}


@pytest.mark.parametrize("position", ["nested", "direct", "null-region", "null-page"])
def test_package_projects_known_pages_and_measured_bounds(server, tmp_path, position):
    region = {"x": 12, "y": 15, "width": 40, "height": 3.5}
    if position == "direct":
        ref = SOURCE | {"page": 4, "region": region | {"unused": TOKEN}}
    else:
        location = {"page": {"number": 4, "unused": TOKEN}, "region": region | {"unused": TOKEN}}
        ref = SOURCE | {"metadata": {"location": location}}
        if position == "null-region":
            ref.update(page=4, region=None)
        elif position == "null-page":
            ref.update(page=None, region=None)
    server.checked["references"][0] = ref | {
        "parent_collection_id": "parent",
        "publication_id": "edition",
    }
    contents = members(export(tmp_path / "located.zip"))
    citation = json.loads(contents["evidence.json"])["citations"][0]
    assert citation["locator"]["page"] == 4
    assert citation["locator"]["region"] == region
    assert citation["provenance"]["publication_id"] == "edition"
    assert citation["provenance"]["parent_collection_id"] == "parent"
    text = contents["excerpts.txt"].decode()
    assert "page 4" in text
    assert "x=12, y=15, width=40, height=3.5 pt" in text
    assert all(TOKEN.encode() not in data for data in contents.values())


def test_package_matches_schema_and_rebuilds_byte_for_byte(server, tmp_path):
    first = export(tmp_path / "first.zip", evidence_ids=["ev-1", "ev-1"])
    second = export(tmp_path / "second.zip", evidence_ids=["ev-1"])
    assert first.read_bytes() == second.read_bytes()
    assert verify_package(first) == []
    contents = members(first)
    schema = json.loads(
        files("munarium_client.evidence_package").joinpath("manifest-v0.schema.json").read_bytes()
    )
    assert schema.pop("$schema") == "https://json-schema.org/draft/2020-12/schema"
    assert schema == Manifest.model_json_schema()
    manifest = Manifest.model_validate_json(contents["manifest.json"])
    assert manifest.version == "v0"
    assert manifest.generator_version == "1.6.0"
    assert manifest.server_version == "1.6.0"
    assert manifest.timestamp == "2026-12-04T17:30:05Z"
    assert manifest.parameters.evidence_ids == ["ev-1"]
    assert manifest.files == {
        name: hashlib.sha256(data).hexdigest()
        for name, data in contents.items()
        if name != "manifest.json"
    }
    assert contents["matrix/01.csv"] == CSV
    payload = json.loads(contents["evidence.json"])
    assert payload["status"] == "review"
    assert payload["provenance"]["effective_on"] == "2026-12-03"
    assert payload["citations"][0]["locator"] == LOCATOR
    assert payload["citations"][0]["provenance"]["index_version"] == "pinned-1"
    assert payload["citations"][1]["locator"] is None
    assert payload["matrix"][0]["rows"] == [
        ["123456789012345678.0100", "=1+1", None],
        ["0.0000", 'Zürich, "yes"', ""],
    ]
    assert payload["matrix"][0]["provenance"]["completeness"]["truncated"] is True
    assert payload["matrix"][0]["provenance"]["redaction"] == {
        "denied_columns": ["internal_notes"],
        "masked": True,
    }
    assert "Chunk location unknown" in contents["excerpts.txt"].decode()
    assert QUOTE in contents["excerpts.txt"].decode()
    assert all(TOKEN.encode() not in data for data in contents.values())


@pytest.mark.parametrize(
    ("fault", "problem"),
    [
        ("modified", "modified file: excerpts.txt"),
        ("missing", "missing file: excerpts.txt"),
        ("extra", "extra file: matrix/08.csv"),
    ],
)
def test_verify_reports_modified_missing_and_extra(server, tmp_path, capsys, fault, problem):
    package = export(tmp_path / "original.zip")
    assert main(["verify", str(package)]) == 0
    entries = members(package)
    if fault == "modified":
        entries["excerpts.txt"] += b"Changed"
    elif fault == "missing":
        del entries["excerpts.txt"]
    else:
        entries["matrix/08.csv"] = b"Unexpected"
    changed = tmp_path / "changed.zip"
    with ZipFile(changed, "w") as archive:
        for name, data in entries.items():
            archive.writestr(name, data)
    assert verify_package(changed) == [problem]
    assert main(["verify", str(changed)]) == 1
    assert problem in capsys.readouterr().err


def test_search_keeps_retrieval_pins_without_making_an_answer(server, tmp_path):
    out = export(tmp_path / "hits.zip", mode="search", index_version="pinned-1", top_k=3)
    assert verify_package(out) == []
    payload = json.loads(members(out)["evidence.json"])
    assert payload["status"] == "search_results" and payload["answer"] is None
    assert payload["provenance"]["envelope"]["event_watermark"] == 17
    assert payload["citations"][0]["locator"] == LOCATOR
    assert [r.url.path for r in server.requests] == ["/version", "/v1.2/search"]


def test_corrupt_seal_never_gets_a_canonical_csv_label(server, tmp_path):
    server.table["artifact_hash"] = "sha256:" + "c" * 64
    entries = members(export(tmp_path / "fallback.zip", evidence_ids=["ev-1"]))
    assert "matrix/01.csv" not in entries
    table = json.loads(entries["evidence.json"])["matrix"][0]
    assert table["status"] == "decoded_rows_only"
    assert table["rows"][0][-1] == table["rows"][1][-1] == ""


@pytest.mark.parametrize(
    ("changes", "status"),
    [
        ({"media_type": "application/vnd.apache.parquet"}, "unsupported_row_format"),
        ({"bytes_len": 33 * 1024 * 1024}, "table_exceeds_export_limit"),
        ({"identity": {"rows": 3, "row_id_rule": "position"}}, "inconsistent_row_projection"),
    ],
)
def test_reports_unavailable_matrix_rows(server, tmp_path, changes, status):
    server.table.update(changes)
    entries = members(export(tmp_path / "partial.zip", evidence_ids=["ev-1"]))
    table = json.loads(entries["evidence.json"])["matrix"][0]
    assert table["status"] == status and table["rows"] is None
    assert "matrix/01.csv" not in entries


@pytest.mark.parametrize(
    "changes",
    [
        {"has_more": True},
        {"has_more": True, "rows": []},
        {"total": 3},
        {"total": 3, "has_more": True},
    ],
    ids=["more_after_the_total", "no_rows_and_more", "final_before_the_total", "short_page"],
)
def test_an_incomplete_row_page_is_not_reported_as_an_oversize_table(server, tmp_path, changes):
    server.table["identity"].pop("rows")
    server.rows.update(changes)
    entries = members(export(tmp_path / "short.zip", evidence_ids=["ev-1"]))
    table = json.loads(entries["evidence.json"])["matrix"][0]
    assert table["status"] == "inconsistent_row_projection" and table["rows"] is None
    assert "matrix/01.csv" not in entries


def test_a_page_beyond_the_export_limit_is_reported_as_oversize(server, tmp_path):
    server.table["identity"].pop("rows")
    server.rows.update({"total": 1001, "has_more": True})
    entries = members(export(tmp_path / "large.zip", evidence_ids=["ev-1"]))
    table = json.loads(entries["evidence.json"])["matrix"][0]
    assert table["status"] == "table_exceeds_export_limit" and table["rows"] is None


@pytest.mark.parametrize("field", ["evidence_id", "from", "rows", "total", "has_more"])
def test_a_row_page_without_one_of_its_fields_does_not_publish(server, tmp_path, field):
    server.rows["from_"] = server.rows["from"]
    del server.rows[field]
    output = tmp_path / "missing.zip"
    with pytest.raises(EvidencePackageError, match="invalid evidence package data"):
        export(output, evidence_ids=["ev-1"])
    assert not output.exists()


def test_refused_evidence_does_not_publish_a_package(server, tmp_path):
    output = tmp_path / "mixed.zip"
    with pytest.raises(UnexpectedError) as error:
        export(output, evidence_ids=["ev-1", "ev-blocked"])
    assert error.value.status == 403
    assert not output.exists()
    assert server.requests[-1].url.path == "/v1/evidence/ev-blocked"


def test_refuses_when_exportable_text_contains_configured_token(server, tmp_path):
    server.checked["content"]["answer"] = f"The Server echoed {TOKEN}"
    path = tmp_path / "echo.zip"
    with pytest.raises(EvidencePackageError, match="configured bearer token") as error:
        export(path)
    assert TOKEN not in str(error.value)
    assert not list(tmp_path.iterdir())


def test_command_reports_missing_extra_before_reading_server(server, monkeypatch, tmp_path, capsys):
    def without_office(module):
        raise ModuleNotFoundError(module)

    monkeypatch.setattr(_office, "import_module", without_office)
    monkeypatch.setenv("MUNARIUM_TOKEN", TOKEN)
    monkeypatch.setenv("MUNARIUM_UID", "reader")
    output = tmp_path / "cli.zip"
    argv = [
        "create",
        str(output),
        "--endpoint",
        OPTIONS.endpoint,
        "--query",
        QUERY,
        "--collection",
        "manuals",
    ]
    assert main([*argv, "--office"]) == 1
    assert "munarium-client[office]" in capsys.readouterr().err
    assert not server.requests
    assert main(argv) == 0
    assert verify_package(output) == []
    assert all(TOKEN.encode() not in data for data in members(output).values())


def test_refuses_to_replace_a_package(server, tmp_path):
    out = tmp_path / "keep.zip"
    out.write_bytes(b"existing")
    with pytest.raises(FileExistsError):
        export(out)
    assert out.read_bytes() == b"existing"
    assert not server.requests


@pytest.fixture
def no_hardlinks(monkeypatch):
    def unsupported(*args):
        raise OSError(errno.ENOTSUP, "hard links are unavailable")

    monkeypatch.setattr(_output.os, "link", unsupported)


def test_publishes_complete_package_without_hardlinks(server, tmp_path, no_hardlinks):
    out = export(tmp_path / "copy.zip")
    assert verify_package(out) == []
    assert list(tmp_path.iterdir()) == [out]


def test_copy_fallback_does_not_overwrite_racing_destination(
    server, tmp_path, no_hardlinks, monkeypatch
):
    rename = _output._rename_new

    def racing_rename(source, destination):
        destination.write_bytes(b"another writer published first")
        rename(source, destination)

    monkeypatch.setattr(_output, "_rename_new", racing_rename)
    out = tmp_path / "race.zip"
    with pytest.raises(FileExistsError):
        export(out)
    assert out.read_bytes() == b"another writer published first"
    assert list(tmp_path.iterdir()) == [out]


def test_copy_fallback_refuses_when_exclusive_rename_is_unavailable(
    server, tmp_path, no_hardlinks, monkeypatch
):
    def unsupported(*args):
        raise OSError(errno.ENOTSUP, "exclusive rename is unavailable")

    monkeypatch.setattr(_output, "_rename_new", unsupported)
    with pytest.raises(EvidencePackageError, match="Could not publish the package atomically"):
        export(tmp_path / "unsupported.zip")
    assert not list(tmp_path.iterdir())


def test_source_checkout_without_installed_metadata_can_export(server, tmp_path, monkeypatch):
    def missing(name):
        raise PackageNotFoundError(name)

    monkeypatch.setattr(evidence_package, "version", missing)
    out = export(tmp_path / "source.zip")
    assert verify_package(out) == []
    assert json.loads(members(out)["manifest.json"])["generator_version"] == "unknown"


def test_base_import_keeps_office_modules_unloaded():
    subprocess.run(
        [
            sys.executable,
            "-c",
            "import sys\n"
            "from munarium_client.evidence_package import create_package\n"
            "from munarium_client.evidence_package.cli import main\n"
            "assert not {'docx', 'openpyxl', 'pptx'}.intersection(sys.modules)",
        ],
        check=True,
    )


def rewrite_package(path, entries):
    with ZipFile(path, "w", compression=ZIP_DEFLATED) as archive:
        for name, data in entries.items():
            archive.writestr(name, data)


@pytest.mark.parametrize("name", ["../evil", "/etc/passwd", "matrix/../x", "evidence.json\n"])
def test_verify_rejects_manifest_paths(server, tmp_path, name):
    entries = members(export(tmp_path / "original.zip"))
    manifest = json.loads(entries["manifest.json"])
    manifest["files"][name] = "a" * 64
    entries["manifest.json"] = json.dumps(manifest).encode()
    out = tmp_path / "bad.zip"
    rewrite_package(out, entries)
    assert verify_package(out) == ["invalid v0 manifest"]


@pytest.mark.parametrize(
    "params",
    [
        {"collections": [""]},
        {"collections": []},
        {"collections": ["manuals"] * 33},
        {"evidence_ids": [""]},
        {"evidence_ids": ["ev-1"] * 9},
        {"top_k": 0},
        {"top_k": 101},
        {"effective_on": "04-12-2026"},
    ],
)
def test_verify_checks_manifest_parameter_bounds(server, tmp_path, params):
    entries = members(export(tmp_path / "original.zip"))
    manifest = json.loads(entries["manifest.json"])
    manifest["parameters"].update(params)
    entries["manifest.json"] = json.dumps(manifest).encode()
    out = tmp_path / "bad.zip"
    rewrite_package(out, entries)
    assert verify_package(out) == ["invalid v0 manifest"]


@pytest.mark.parametrize(
    "params",
    [
        {"mode": "answer", "top_k": 3},
        {"mode": "answer", "index_version": "pinned-1"},
        {"mode": "search", "effective_on": "2026-12-04"},
        {"mode": "search", "collections": ["manuals", "policies"]},
    ],
)
def test_verify_checks_manifest_mode(server, tmp_path, params):
    entries = members(export(tmp_path / "original.zip"))
    manifest = json.loads(entries["manifest.json"])
    manifest["parameters"].update(params)
    entries["manifest.json"] = json.dumps(manifest).encode()
    out = tmp_path / "wrong-mode.zip"
    rewrite_package(out, entries)
    assert verify_package(out) == ["invalid v0 manifest"]


def test_verify_rejects_non_ascii_timestamp_digits(server, tmp_path):
    entries = members(export(tmp_path / "original.zip"))
    manifest = json.loads(entries["manifest.json"])
    manifest["timestamp"] = "\u0662026-12-04T17:30:05Z"
    entries["manifest.json"] = json.dumps(manifest).encode()
    out = tmp_path / "non-ascii.zip"
    rewrite_package(out, entries)
    assert verify_package(out) == ["invalid v0 manifest"]


def test_verify_caps_manifest_independently_of_package(server, tmp_path):
    entries = members(export(tmp_path / "original.zip"))
    entries["manifest.json"] += b" " * (1024 * 1024)
    out = tmp_path / "large-manifest.zip"
    rewrite_package(out, entries)
    assert verify_package(out) == ["manifest exceeds the v0 size limit (1 MiB)"]


def test_export_does_not_publish_oversize_manifest(server, tmp_path, monkeypatch):
    monkeypatch.setattr(_output, "MAX_MANIFEST_BYTES", 256)
    with pytest.raises(EvidencePackageError, match="Manifest exceeds the v0 size limit"):
        export(tmp_path / "large-manifest.zip")
    assert not list(tmp_path.iterdir())


@pytest.mark.parametrize(
    ("fault", "problem"),
    [
        ("missing", "missing file: manifest.json"),
        ("truncated JSON", "invalid v0 manifest"),
        ("missing declaration", "invalid v0 manifest"),
        ("Office declared without members", "invalid v0 manifest Office file list"),
        ("Office member without flag", "invalid v0 manifest Office file list"),
    ],
)
def test_verify_rejects_invalid_manifest(server, tmp_path, fault, problem):
    entries = members(export(tmp_path / "original.zip"))
    manifest = json.loads(entries["manifest.json"])
    if fault == "missing":
        del entries["manifest.json"]
    elif fault == "truncated JSON":
        entries["manifest.json"] = b"{"
    else:
        if fault == "missing declaration":
            del manifest["files"]["evidence.json"]
        elif fault == "Office declared without members":
            manifest["parameters"]["office"] = True
        else:
            entries["report.docx"] = b"dummy content"
            manifest["files"]["report.docx"] = hashlib.sha256(entries["report.docx"]).hexdigest()
        entries["manifest.json"] = json.dumps(manifest).encode()
    out = tmp_path / "bad.zip"
    rewrite_package(out, entries)
    assert verify_package(out) == [problem]


@pytest.mark.parametrize("name", ["notes.txt", "../evil", "/etc/passwd", "matrix/../x"])
def test_verify_rejects_unexpected_zip_names(server, tmp_path, name):
    entries = members(export(tmp_path / "original.zip"))
    entries[name] = b"unexpected"
    out = tmp_path / "bad.zip"
    rewrite_package(out, entries)
    assert verify_package(out) == ["extra file: unexpected ZIP member name"]


def test_verify_rejects_duplicate_zip_members(server, tmp_path):
    out = export(tmp_path / "duplicate.zip")
    with ZipFile(out, "a") as archive, pytest.warns(UserWarning, match="Duplicate name"):
        archive.writestr("excerpts.txt", b"second file with the same name")
    assert verify_package(out) == ["duplicate ZIP member"]


def test_verify_rejects_symlinks(server, tmp_path):
    out = export(tmp_path / "symlink.zip")
    entry = ZipInfo("matrix/01.csv")
    entry.create_system = 3
    entry.external_attr = (S_IFLNK | 0o777) << 16
    with ZipFile(out, "a") as archive:
        archive.writestr(entry, "../evidence.json")
    assert verify_package(out) == ["non-regular ZIP member"]


@pytest.mark.parametrize("name", ["manifest.json", "excerpts.txt"])
def test_verify_limits_decompressed_bytes_even_when_header_understates_size(
    server, tmp_path, monkeypatch, name
):
    entries = members(export(tmp_path / "original.zip"))
    prefix = entries.pop(name)
    out = tmp_path / "understated.zip"
    rewrite_package(out, entries | {name: prefix + b" " * 32_768})
    with ZipFile(out) as archive:
        local_header = archive.getinfo(name).header_offset
    raw = bytearray(out.read_bytes())
    central_header = raw.rindex(b"PK\x01\x02")
    # Both headers describe just the prefix, including the prefix's CRC.
    pack_into("<I", raw, local_header + 14, crc32(prefix))
    pack_into("<I", raw, local_header + 22, len(prefix))
    pack_into("<I", raw, central_header + 16, crc32(prefix))
    pack_into("<I", raw, central_header + 24, len(prefix))
    out.write_bytes(raw)
    with ZipFile(out) as archive:
        assert archive.getinfo(name).file_size == len(prefix)
        assert sum(entry.file_size for entry in archive.infolist()) < 4_096
    if name == "manifest.json":
        monkeypatch.setattr(_format, "MAX_MANIFEST_BYTES", 4_096)
        assert verify_package(out) == ["manifest exceeds the v0 size limit (1 MiB)"]
    else:
        monkeypatch.setattr(_format, "MAX_BYTES", 4_096)
        assert verify_package(out) == ["package exceeds the v0 size limit"]


def test_verify_reports_corrupt_deflate(server, tmp_path):
    entries = members(export(tmp_path / "original.zip"))
    out = tmp_path / "corrupt-deflate.zip"
    rewrite_package(out, entries)
    with ZipFile(out) as archive:
        offset = archive.getinfo("excerpts.txt").header_offset + 30 + len("excerpts.txt")
    raw = bytearray(out.read_bytes())
    raw[offset] |= 0b110  # Reserved DEFLATE block type
    out.write_bytes(raw)
    assert verify_package(out) == ["modified file: excerpts.txt"]


def test_verify_reports_eof_during_member_read(server, tmp_path, monkeypatch):
    out = export(tmp_path / "unexpected-eof.zip")
    open_member = ZipFile.open

    def interrupted(archive, member, *args, **kwargs):
        if isinstance(member, ZipInfo) and member.filename == "excerpts.txt":
            raise EOFError
        return open_member(archive, member, *args, **kwargs)

    monkeypatch.setattr(ZipFile, "open", interrupted)
    assert verify_package(out) == ["modified file: excerpts.txt"]


def test_office_round_trip_passive_and_byte_identical(server, tmp_path):
    docx = pytest.importorskip("docx")
    openpyxl = pytest.importorskip("openpyxl")
    pptx = pytest.importorskip("pptx")
    path = export(tmp_path / "office.zip", office=True, evidence_ids=["ev-1"])
    second = export(tmp_path / "rebuild.zip", office=True, evidence_ids=["ev-1"])
    assert path.read_bytes() == second.read_bytes()
    assert verify_package(path) == []
    with ZipFile(path) as archive:
        assert all(entry.create_system == 3 for entry in archive.infolist())
    entries = members(path)
    word = docx.Document(BytesIO(entries["report.docx"]))
    assert QUOTE in [p.text for p in word.paragraphs]
    assert any("[p1] Launch guide.docx" in p.text for p in word.paragraphs)
    book = openpyxl.load_workbook(BytesIO(entries["tables.xlsx"]))
    assert book["Citations"]["D2"].value == QUOTE
    assert book["Table 1"]["A2"].value == "123456789012345678.0100"
    assert book["Table 1"]["B2"].value == "=1+1"
    assert book["Table 1"]["B2"].data_type == "s"
    assert book["Table 1"]["C2"].value == "[null]"
    assert book["Table 1"]["C3"].value == "[empty string]"
    for sheet in book:
        for row in sheet.iter_rows():
            assert all(cell.number_format == "@" and cell.quotePrefix for cell in row)
    deck = pptx.Presentation(BytesIO(entries["summary.pptx"]))
    texts = [shape.text for slide in deck.slides for shape in slide.shapes if shape.has_text_frame]
    assert any(QUOTE in text and "[p1] Launch guide.docx" in text for text in texts)
    for name in ["report.docx", "tables.xlsx", "summary.pptx"]:
        with ZipFile(BytesIO(entries[name])) as archive:
            assert all(
                entry.create_system == 3 and entry.compress_type == ZIP_DEFLATED
                for entry in archive.infolist()
            )
            assert b"2026-12-04T17:30:05Z" in archive.read("docProps/core.xml")
            for inner in archive.namelist():
                data = archive.read(inner)
                assert TOKEN.encode() not in data
                assert b'TargetMode="External"' not in data
                assert "vbaProject" not in inner


def test_spreadsheet_preserves_formula_prefixes_as_quoted_text():
    openpyxl = pytest.importorskip("openpyxl")
    values = [
        f"{leading}{character}1+1"
        for leading in ("", " \u2003")
        for character in ("=", "+", "-", "@", "\t", "\r")
    ]
    citations = [Citation("p1", text, {"source_path": "manual.txt"}, None) for text in values]
    evidence = Evidence("supported", "Answer", citations, {})
    columns = [{"name": text, "nullable": False} for text in values]
    table = Table(
        "ev-1",
        {"schema": {"columns": columns}, "completeness": {"truncated": False}},
        values,
        rows=[values],
    )
    data = _office._spreadsheet(openpyxl, evidence, [table], STAMP)
    book = openpyxl.load_workbook(BytesIO(data))
    for number, text in enumerate(values, 1):
        for cell in (
            book["Table 1"].cell(1, number),
            book["Table 1"].cell(2, number),
            book["Citations"].cell(number + 1, 4),
        ):
            assert (cell.value, cell.data_type, cell.number_format, cell.quotePrefix) == (
                text,
                "s",
                "@",
                True,
            )


def test_office_sanitizes_status_and_keeps_spaceless_preview(server, tmp_path):
    docx = pytest.importorskip("docx")
    pytest.importorskip("openpyxl")
    pptx = pytest.importorskip("pptx")
    server.checked["content"].update(
        status="review\x00",
        answer="識" * 1600,
        citations=[{"id": "p1", "quote": "証" * 500}],
    )
    payload = members(export(tmp_path / "long-preview.zip", office=True))
    word = docx.Document(BytesIO(payload["report.docx"]))
    assert any("Status: review\ufffd" == paragraph.text for paragraph in word.paragraphs)
    deck = pptx.Presentation(BytesIO(payload["summary.pptx"]))
    text = "\n".join(
        shape.text for slide in deck.slides for shape in slide.shapes if shape.has_text_frame
    )
    assert "Status: review\ufffd" in text
    assert "識" * 32 in text and "証" * 32 in text
    assert "[see report.docx]" in text


def test_evidence_package_reads_server_170_null_and_empty_rows_directly(server):
    # Ten nullable empty-string rows plus explicit NULL rows exceed the legacy
    # 8-ambiguous-cell search cap; when Server 1.7.0 returns JSON null for NULL,
    # _recover_csv needs zero guesses and verifies the exact sealed CSV bytes.
    lines = ['"id","optional"']
    wire_rows = []
    for i in range(10):
        lines.append(f'"{i}",""')
        wire_rows.append({"id": str(i), "optional": ""})
    lines.append('"10",')
    wire_rows.append({"id": "10", "optional": None})
    lines.append('"11","line 1\n""quoted"""')
    wire_rows.append({"id": "11", "optional": 'line 1\n"quoted"'})
    csv_bytes = ("\n".join(lines) + "\n").encode("utf-8")

    server.table["bytes_len"] = len(csv_bytes)
    server.table["artifact_hash"] = "sha256:" + hashlib.sha256(csv_bytes).hexdigest()
    server.table["schema"]["columns"] = [
        {"id": "a", "name": "id", "type": "string", "nullable": False},
        {"id": "b", "name": "optional", "type": "string", "nullable": True},
    ]
    server.table["identity"]["rows"] = len(wire_rows)
    server.rows = {
        "evidence_id": "ev-1",
        "from": 0,
        "total": len(wire_rows),
        "has_more": False,
        "rows": wire_rows,
    }

    with httpx.Client(transport=httpx.MockTransport(server)) as http_client:
        api = ServerApiClient(OPTIONS, http_client=http_client)
        table, data = evidence_package._reads.read_table(api, "ev-1")

    assert table.status == "sealed_csv_verified"
    assert data == csv_bytes
    assert table.rows is not None
    assert table.rows[0] == ["0", ""]
    assert table.rows[10] == ["10", None]
    assert table.rows[11] == ["11", 'line 1\n"quoted"']
