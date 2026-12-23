# SPDX-License-Identifier: Apache-2.0
"""Server 1.6.0 operations used by the walkthrough."""

import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

from munarium_client import ApiRequest, ApiResponse, ServerApiClient

from .evidence import EvidencePointer


def response_object(response: ApiResponse) -> dict[str, Any]:
    value = response.json()
    if not isinstance(value, dict):
        raise ValueError("Expected a Server response object")
    return value


def apply_yaml(operation: Callable[[ApiRequest], ApiResponse], path: Path) -> None:
    operation(ApiRequest(body=path.read_bytes(), content_type="text/yaml"))


def wait_for_run_state(
    server: ServerApiClient, run_id: str, expected: str
) -> dict[str, Any]:
    deadline = time.monotonic() + 180
    request = ApiRequest(path={"run_id": run_id})
    while time.monotonic() < deadline:
        status = response_object(server.get_run(request))
        if status["state"] == expected:
            return status
        if status["state"] in {"done", "failed", "cancelled"}:
            raise RuntimeError(
                f"Run {run_id} reached {status['state']} before {expected}"
            )
        time.sleep(1)
    raise TimeoutError(f"Run {run_id} did not reach {expected}")


def read_evidence(
    server: ServerApiClient, pointer: EvidencePointer, columns: tuple[str, ...]
) -> list[dict[str, object]]:
    request_path = {"evidence_id": pointer.evidence_id}
    manifest = response_object(server.get_manifest(ApiRequest(path=request_path)))
    if (
        manifest["evidence_id"] != pointer.evidence_id
        or manifest["tenant"] != "slices"
        or manifest["logical_result_hash"] != pointer.logical_result_hash
    ):
        raise ValueError(
            f"Manifest hash differs from document for {pointer.evidence_id}"
        )

    completeness = manifest["completeness"]
    if tuple(column["name"] for column in manifest["schema"]["columns"]) != columns:
        raise ValueError(f"Unexpected evidence columns for {pointer.evidence_id}")
    if completeness["truncated"] or completeness.get("rows_excluded"):
        raise ValueError(f"Incomplete manifest for {pointer.evidence_id}")
    rows: list[dict[str, object]] = []
    total = completeness.get("rows_covered")
    if type(total) is not int or total < 0:
        raise ValueError(f"Invalid manifest row count for {pointer.evidence_id}")
    while True:
        page = response_object(
            server.get_rows(
                ApiRequest(
                    path=request_path, query=[("from", str(len(rows))), ("limit", "1")]
                )
            )
        )
        batch = page["rows"]
        if (
            page["evidence_id"] != pointer.evidence_id
            or page["from"] != len(rows)
            or page["total"] != total
            or len(batch) != min(1, total - len(rows))
        ):
            raise ValueError(f"Incomplete evidence page for {pointer.evidence_id}")
        rows.extend(batch)
        if any(row.keys() != set(columns) for row in batch):
            raise ValueError(f"Unexpected row columns for {pointer.evidence_id}")
        has_more = len(rows) < total
        if page["has_more"] is not has_more:
            raise ValueError(f"Invalid evidence pagination for {pointer.evidence_id}")
        if not has_more:
            return rows
