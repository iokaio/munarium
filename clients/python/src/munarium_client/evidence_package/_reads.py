# SPDX-License-Identifier: Apache-2.0
"""Project authorized SDK responses into the v0 evidence payload."""

from __future__ import annotations

import math
import re
from dataclasses import asdict, dataclass
from itertools import combinations
from typing import Any

from .. import ApiRequest, ServerApiClient
from .._evidence_table import validate_wire_page
from ..models import SearchResult
from ._format import MAX_BYTES, MAX_ROWS, EvidencePackageError, Parameters, sha256

_CITATION_FIELDS = (
    "collection_id",
    "collection_name",
    "parent_collection_id",
    "publication_id",
    "index_version",
    "source_id",
    "source_path",
    "source_content_hash",
    "chunk_id",
)


def _pick(value: dict[str, Any], *keys: str) -> dict[str, Any]:
    return {key: value[key] for key in keys if key in value}


@dataclass
class Citation:
    id: str
    text: str
    provenance: dict[str, Any]
    locator: dict[str, Any] | None

    @property
    def path(self) -> str:
        return str(self.provenance["source_path"])

    @property
    def location_text(self) -> str:
        if self.locator is None:
            return "Chunk location unknown"
        numbers = self.locator.get("numbers")
        unit = self.locator.get("unit")
        start = self.locator.get("character_start")
        length = self.locator.get("character_length")
        parts = []
        if unit and numbers:
            parts.append(f"{unit} " + ", ".join(map(str, numbers)))
        page = self.locator.get("page")
        if page and (unit != "page" or numbers != [page]):
            parts.append(f"page {page}")
        if region := self.locator.get("region"):
            parts.append(", ".join(f"{key}={region[key]}" for key in _BOUNDS) + " pt")
        if isinstance(start, int) and isinstance(length, int):
            parts.append(f"extracted characters [{start}, {start + length})")
        return " / ".join(parts) or "Chunk location unknown"


_BOUNDS = ("x", "y", "width", "height")


def _locator(metadata: object, reference: dict[str, Any] | None = None) -> dict[str, Any] | None:
    location = metadata.get("location") if isinstance(metadata, dict) else None
    if not isinstance(location, dict):
        location = {}
    fields = _pick(
        location,
        "unit",
        "numbers",
        "utf8_start",
        "utf8_length",
        "character_start",
        "character_length",
    )
    # Exact locators carry a nested page. Answer references also expose a
    # one-based page directly. Only keep measured numeric bounds on a known page.
    reference = reference or {}
    page = reference.get("page")
    if page is None:
        page = location.get("page")
    if isinstance(page, dict):
        page = page.get("number")
    if type(page) is int and page > 0:
        fields["page"] = page
        region = reference.get("region")
        if region is None:
            region = location.get("region")
        if (
            isinstance(region, dict)
            and all(
                type(region.get(k)) in (int, float) and 0 <= region[k] < math.inf for k in _BOUNDS
            )
            and region["width"] > 0
            and region["height"] > 0
        ):
            fields["region"] = _pick(region, *_BOUNDS)
    return fields or None


@dataclass
class Evidence:
    status: str
    answer: str | None
    citations: list[Citation]
    provenance: dict[str, Any]

    def excerpts(self) -> str:
        return "".join(
            f"[{ref.id}] {ref.path}\n{ref.location_text}\n{ref.text}\n\n" for ref in self.citations
        )


def read_evidence(api: ServerApiClient, query: str, params: Parameters) -> Evidence:
    if params.mode == "search":
        request: dict[str, Any] = {"query": query, "collection": params.collections[0]}
        if params.index_version is not None:
            request["index_version"] = params.index_version
        if params.top_k is not None:
            request["top_k"] = params.top_k
        result = api.search_collection(ApiRequest.json(request)).json()
        search = SearchResult.model_validate(result)
        return Evidence(
            "search_results",
            None,
            [
                Citation(
                    f"hit-{rank}",
                    hit.text,
                    _pick(
                        hit.model_dump(), *_CITATION_FIELDS, "score", "lexical_rank", "vector_rank"
                    )
                    | {"index_version": search.envelope.index_version},
                    _locator(hit.metadata),
                )
                for rank, hit in enumerate(search.hits, 1)
            ],
            {
                "envelope": _pick(
                    search.envelope.model_dump(),
                    "chunk_ids",
                    "source_ids",
                    "source_paths",
                    "source_content_hashes",
                    "index_version",
                    "event_watermark",
                    "provider_fingerprint",
                ),
                "vocabulary_revision": result.get("vocabulary_revision"),
            },
        )

    request = {"question": query, "collections": params.collections}
    if params.effective_on is not None:
        request["effective_on"] = params.effective_on
    result = api.query_collections(ApiRequest.json(request)).json()
    content = result["content"]
    references = {ref["id"]: ref for ref in result["references"]}
    citations = [
        Citation(
            cite["id"],
            cite["quote"],
            _pick(references[cite["id"]], *_CITATION_FIELDS),
            _locator(references[cite["id"]].get("metadata"), references[cite["id"]]),
        )
        for cite in content["citations"]
    ]
    return Evidence(
        content["status"],
        content["answer"],
        citations,
        _pick(
            result,
            "api_version",
            "provider",
            "model",
            "effective_on",
            "governance_revisions",
            "vocabulary_revisions",
        ),
    )


@dataclass
class Table:
    evidence_id: str
    provenance: dict[str, Any]
    columns: list[str]
    rows: list[list[str | None]] | None = None
    status: str = "rows_unavailable"
    csv_file: str | None = None


def _quoted(value: str) -> bytes:
    return ('"' + value.replace('"', '""') + '"').encode("utf-8")


def _recover_csv(
    table: Table,
    nullable: list[bool],
    bytes_len: int,
    artifact_hash: str,
) -> bytes | None:
    """Recover original bytes only when the sealed length and digest agree."""
    assert table.rows is not None
    parts = [b",".join(map(_quoted, table.columns)) + b"\n"]
    ambiguous: list[tuple[int, int, int]] = []
    for row_num, row in enumerate(table.rows):
        for col_num, value in enumerate(row):
            if col_num:
                parts.append(b",")
            if value == "" and nullable[col_num]:
                ambiguous.append((len(parts), row_num, col_num))
            parts.append(b"" if value is None else _quoted(value))
        parts.append(b"\n")

    # The public rows API drops CSV quoting. A quoted empty value costs
    # exactly two more bytes than null. Bound the search over mixed cases.
    extra = sum(map(len, parts)) - bytes_len
    if extra < 0 or extra % 2 or extra // 2 > len(ambiguous):
        return None
    null_count = extra // 2
    if null_count not in (0, len(ambiguous)) and (len(ambiguous) > 8 or bytes_len > 1024 * 1024):
        return None
    for nulls in combinations(ambiguous, null_count):
        candidate_parts = parts.copy()
        for i, _, _ in nulls:
            candidate_parts[i] = b""
        candidate = b"".join(candidate_parts)
        if "sha256:" + sha256(candidate) == artifact_hash:
            for _, row_num, col_num in nulls:
                table.rows[row_num][col_num] = None
            return candidate
    return None


def read_table(api: ServerApiClient, evidence_id: str) -> tuple[Table, bytes | None]:
    path = {"evidence_id": evidence_id}
    manifest = api.get_manifest(ApiRequest(path=path)).json()
    if manifest["evidence_id"] != evidence_id:
        raise EvidencePackageError("Server returned a different Matrix evidence ID")
    columns = [
        _pick(
            col,
            "id",
            "name",
            "type",
            "nullable",
            "scale",
            "unit",
            "additivity",
            "key",
            "element_type",
        )
        for col in manifest["schema"]["columns"]
    ]
    provenance = _pick(
        manifest,
        "contract_version",
        "canon",
        "tenant",
        "kind",
        "media_type",
        "logical_result_hash",
        "artifact_hash",
        "bytes_len",
    )
    for key, fields in {
        "source": ("source_id", "source_version", "adapter"),
        "versions": ("query_contract", "claim_mapping", "policy", "semantic_provider", "render"),
        "identity": ("row_id_rule", "order_by", "rows"),
        "completeness": (
            "truncated",
            "declared_max_rows",
            "rows_covered",
            "rows_excluded",
            "exclusion_reason",
        ),
        "authorization_class": ("access_level", "compartments"),
        "execution": ("started_at", "ended_at"),
    }.items():
        provenance[key] = _pick(manifest[key], *fields)
    if "redaction" in manifest:
        provenance["redaction"] = _pick(manifest["redaction"], "denied_columns", "masked")
    provenance["schema"] = {"columns": columns}
    provenance["snapshot_vector"] = [
        _pick(
            marker,
            "source_id",
            "marker",
            "isolation",
            "started_at",
            "ended_at",
            "replay_level",
            "replay_expires_at",
        )
        for marker in manifest["snapshot_vector"]
    ]
    table = Table(evidence_id, provenance, [col["name"] for col in columns])
    if manifest["canon"] != "canon@1" or manifest["media_type"] != "text/csv; charset=utf-8":
        table.status = "unsupported_row_format"
        return table, None
    bytes_len = manifest["bytes_len"]
    row_count = manifest["identity"].get("rows")
    if bytes_len > MAX_BYTES or (row_count is not None and row_count > MAX_ROWS):
        table.status = "table_exceeds_export_limit"
        return table, None
    result = api.get_rows(ApiRequest(path=path, query=[("from", "0"), ("limit", str(MAX_ROWS))]))
    if len(result.body) > MAX_BYTES:
        table.status = "table_exceeds_export_limit"
        return table, None
    page = validate_wire_page(result.json())
    if page.evidence_id != evidence_id or page.from_ != 0:
        raise EvidencePackageError("Server returned a different Matrix row window")
    if page.total > MAX_ROWS and page.has_more and page.rows and len(page.rows) <= MAX_ROWS:
        table.status = "table_exceeds_export_limit"
        return table, None
    if (
        page.has_more
        or len(page.rows) > MAX_ROWS
        or len(set(table.columns)) != len(table.columns)
        or (row_count is not None and row_count != len(page.rows))
        or page.total != len(page.rows)
        or any(set(row) != set(table.columns) for row in page.rows)
        or any(
            value is not None and not isinstance(value, str)
            for row in page.rows
            for value in row.values()
        )
    ):
        table.status = "inconsistent_row_projection"
        return table, None
    table.rows = [[row[col] for col in table.columns] for row in page.rows]
    artifact_hash = manifest["artifact_hash"]
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", artifact_hash):
        raise EvidencePackageError("Server returned an invalid sealed artifact hash")
    data = _recover_csv(table, [col["nullable"] for col in columns], bytes_len, artifact_hash)
    table.status = "sealed_csv_verified" if data is not None else "decoded_rows_only"
    return table, data


def evidence_json(evidence: Evidence, tables: list[Table]) -> dict[str, Any]:
    return asdict(evidence) | {"matrix": [asdict(table) for table in tables]}
