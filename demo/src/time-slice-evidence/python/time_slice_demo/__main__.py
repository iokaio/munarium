# SPDX-License-Identifier: Apache-2.0
"""Run the time-slice evidence contract on the isolated fixture stack."""

import hashlib
import os
import subprocess
import sys
import time
from collections.abc import Callable
from datetime import date
from pathlib import Path
from typing import Any

from munarium_client import ApiRequest, ClientOptions, ServerApiClient, UnexpectedError
from munarium_matrix import MatrixClient, MatrixError  # type: ignore[import-untyped]

from .evidence import EvidencePointer, evidence_pointers
from .matrix import capture_slice
from .server import apply_yaml, read_evidence, response_object, wait_for_run_state

FIXTURES = Path("/fixtures")
COLLECTION = "workshop-evidence"
PROVIDER = "workshop-lens"
FOLDER = "workshop-policies"
DATES = (date(2026, 9, 30), date(2026, 10, 31))
HISTORY_REQUIRED = "query_document_history_required"
SLICE_CHANGED = "query_document_slice_changed"
HASH_QUERY = "Juniper Workshop production work orders station stock ceramic dispatch handling policies"

type SourceVersion = tuple[str, str]
type DocumentProofs = dict[str, tuple[SourceVersion, dict[str, EvidencePointer]]]

SECTION_COLUMNS: dict[str, dict[str, tuple[str, ...]]] = {
    "production-slices": {
        "stations": ("order_id", "station_name", "units"),
        "orders": ("order_id", "units"),
    },
    "stock-slices": {"stock": ("id", "revision", "units")},
}


def require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def wait_for[T](
    description: str, read: Callable[[], T | None], seconds: int = 180
) -> T:
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        result = read()
        if result is not None:
            return result
        time.sleep(1)
    raise TimeoutError(f"Timed out waiting for {description}")


def apply_assets(matrix: MatrixClient, *names: str) -> None:
    for name in names:
        matrix.apply((FIXTURES / "assets" / f"{name}.yaml").read_text(encoding="utf-8"))


def stage(source: str, revision: str) -> None:
    subprocess.run([sys.executable, "/fixture.py", source, revision], check=True)


def synchronize_policies(
    matrix: MatrixClient,
    management: MatrixClient,
    server: ServerApiClient,
    server_management: ServerApiClient,
) -> dict[str, str]:
    apply_assets(matrix, "folder-source")

    def sync() -> None:
        require(
            matrix.sync_documents(FOLDER).accepted == 1, "Folder scan was not queued"
        )

    def item(name: str, phase: str) -> dict[str, Any]:
        expected = hashlib.sha256(
            (FIXTURES / "folder" / phase / name).read_bytes()
        ).hexdigest()

        def read() -> dict[str, Any] | None:
            try:
                status: dict[str, Any] = management.document_status(FOLDER, name)
            except MatrixError as error:
                if error.status == 404:
                    return None
                raise
            require(
                status["assetRef"] == f"{FOLDER}@1"
                and status["itemId"] == name
                and status["serverPath"].startswith("workshop/policies/")
                and status["serverPath"].endswith("/" + name),
                f"Unexpected folder binding for {name}",
            )
            if status["provenance"]["sourceVersion"] == f"sha256:{expected}":
                return status
            return None

        return wait_for(name, read)

    sync()
    original = item("handling.md", "initial")
    retired = item("retired.md", "initial")
    for name in ("handling.md", "dispatch.md"):
        target = Path("/policies") / name
        pending = target.with_suffix(".tmp")
        markdown = (FIXTURES / "folder" / "updated" / name).read_text(encoding="utf-8")
        pending.write_bytes(markdown.encode("utf-8"))
        pending.replace(target)
    (Path("/policies") / "retired.md").unlink()
    sync()
    updated = {
        name: item(name, "updated")["serverPath"]
        for name in ("dispatch.md", "handling.md")
    }
    require(
        updated["handling.md"] == original["serverPath"],
        "Updated policy changed source path",
    )

    def deletion() -> dict[str, Any] | None:
        events: list[dict[str, Any]] = management.document_denials()["events"]
        for event in events:
            if (
                event["assetRef"] == retired["assetRef"]
                and event["itemId"] == "retired.md"
                and event["serverPath"] == retired["serverPath"]
                and event["reason"] == "deleted"
            ):
                return event
        return None

    event = wait_for("deletion from the completed folder scan", deletion)
    retention = response_object(
        server_management.change_source_retention(
            ApiRequest.json({"path": event["serverPath"], "action": "deny"})
        )
    )
    require(
        retention["path"] == event["serverPath"] and retention["denied"] is True,
        "Server did not confirm the exact retired-path denial",
    )
    try:
        server.get_source(ApiRequest(path={"source_id": retention["source_id"]}))
    except UnexpectedError as error:
        if error.status != 410:
            raise
    else:
        raise RuntimeError("Server still serves the retired policy")
    acknowledgement = management.acknowledge_document_denial(event["id"])
    require(
        acknowledgement["acknowledged"] is True, "Matrix did not acknowledge the denial"
    )
    return updated


def capture_documents(matrix: MatrixClient) -> dict[str, tuple[str, date]]:
    documents: dict[str, tuple[str, date]] = {}

    def publish(name: str, when: date) -> None:
        result = capture_slice(matrix, name, when)
        path = f"workshop/slices/{name}/{when}.md"
        if result is None or result.path != path:
            raise RuntimeError(f"Expected publication of {path}")
        documents[path] = (name, when)

    apply_assets(
        matrix,
        "postgres-source",
        "workshop-joined",
        "workshop-orders",
        "production-slices",
    )
    publish("production-slices", DATES[0])
    stage("postgres", "second")
    publish("production-slices", DATES[1])
    stage("dynamo", "initial")
    apply_assets(matrix, "dynamo-source", "workshop-stock", "stock-slices")
    publish("stock-slices", DATES[0])
    stage("dynamo", "second")
    publish("stock-slices", DATES[1])
    for refusal in ("no-history", "unbounded-join"):
        apply_assets(matrix, f"workshop-{refusal.removesuffix('-join')}", refusal)
        capture_slice(matrix, refusal, DATES[0], HISTORY_REQUIRED)
    return documents


def verify_changed_slice(matrix: MatrixClient) -> None:
    stage("postgres", "changed")
    original_path = f"workshop/slices/production-slices/{DATES[0]}.md"
    capture_slice(matrix, "production-slices", DATES[0], SLICE_CHANGED, original_path)
    require(
        any(
            status.slice == DATES[0]
            and status.path == original_path
            and status.published
            for status in matrix.query_document_slices("production-slices")
        ),
        "Changed slice refusal did not preserve the original publication",
    )


def build_hash(server: ServerApiClient) -> None:
    apply_yaml(server.apply_shape, FIXTURES / "assets" / "shape.yaml")
    apply_yaml(server.apply_runbook, FIXTURES / "assets" / "runbook.yaml")
    run_id = response_object(server.run_runbook(ApiRequest(path={"name": COLLECTION})))[
        "run_id"
    ]
    status = wait_for_run_state(server, run_id, "awaiting_approval")
    resolved = [
        step
        for step in status["steps"]
        if step["name"] == f"resolveSources:{COLLECTION}"
    ]
    require(
        len(resolved) == 1
        and resolved[0]["detail"]["sources"] == 6
        and resolved[0]["detail"]["missing_declared_hashes"] == [],
        "Expected four slices and both policies to resolve before cutover",
    )
    approval = [
        step for step in status["steps"] if step["state"] == "awaiting_approval"
    ]
    require(
        len(approval) == 1 and approval[0]["name"] == f"cutover:{COLLECTION}",
        "Unexpected pending index cutover",
    )
    require(
        {step["name"] for step in status["steps"] if step["state"] == "done"}
        >= {f"buildIndex:{COLLECTION}", f"verify:{COLLECTION}"},
        "Index build or verification did not complete",
    )
    server.approve_step(
        ApiRequest(path={"run_id": run_id, "ordinal": str(approval[0]["ordinal"])})
    )
    wait_for_run_state(server, run_id, "done")


def enroll_lens(server: ServerApiClient, management: ServerApiClient) -> None:
    apply_yaml(server.apply_provider, FIXTURES / "assets" / "lens.yaml")
    probe = response_object(
        management.probe_provider(ApiRequest(path={"name": PROVIDER}))
    )
    require(
        probe["passed"] is True and probe["embed_dimensions"] == 768,
        "Lens probe failed",
    )
    path = {"id": COLLECTION}
    bound = response_object(
        management.put_inference(
            ApiRequest.json(
                {
                    "expected_revision": 0,
                    "provider_config": PROVIDER,
                    "embedding": {"model": "gte-modernbert-base-int8"},
                    "rerank": {
                        "model": "gte-reranker-modernbert-base-int8",
                        "max_candidates": 8,
                    },
                    "shadow": {"semantic_index": False, "rerank": False},
                    "timeout_ms": 60_000,
                },
                path=path,
            )
        )
    )
    job = response_object(
        server.enqueue_job(
            ApiRequest.json(
                {
                    "kind": "semantic",
                    "collection_id": bound["collection_id"],
                }
            )
        )
    )

    def complete() -> bool | None:
        state = response_object(
            server.get_job(ApiRequest(path={"job_id": job["job_id"]}))
        )["state"]
        if state == "succeeded":
            return True
        require(
            state not in {"failed", "cancelled", "superseded"},
            f"Semantic build ended: {state}",
        )
        return None

    wait_for("semantic index", complete, seconds=300)
    binding = response_object(management.get_inference(ApiRequest(path=path)))
    management.enroll_inference(
        ApiRequest.json({"expected_revision": binding["revision"]}, path=path)
    )


def search(
    server: ServerApiClient, query: str, semantic: bool
) -> dict[str, list[dict[str, Any]]]:
    result = response_object(
        server.hybrid_search(
            ApiRequest.json(
                {
                    "query": query,
                    "top_k": 20,
                    "filter": {"collections": [COLLECTION]},
                    "disclose_execution": True,
                }
            )
        )
    )
    applied = {
        stage["stage"]
        for stage in result["execution"].get("stages", [])
        if stage["applied"]
    }
    for stage in ("embedding", "reranking"):
        require((stage in applied) is semantic, f"Unexpected application of {stage}")
    if not semantic:
        require(
            result["envelope"]["provider_fingerprint"] == "local/local-hash@1/256",
            "Search did not use the local hash embedder",
        )
    by_path: dict[str, list[dict[str, Any]]] = {}
    for hit in result["hits"]:
        by_path.setdefault(hit["source_path"], []).append(hit)
    return by_path


def source_chunks(
    server: ServerApiClient, path: str, hits: dict[str, list[dict[str, Any]]]
) -> tuple[SourceVersion, list[str]]:
    matches = hits.get(path, [])
    require(bool(matches), f"Search did not cite {path}; returned {sorted(hits)}")
    source_id = matches[0]["source_id"]
    source = response_object(
        server.get_source(ApiRequest(path={"source_id": source_id}))
    )
    digest = source["content_hash"]
    require(
        source["source_id"] == source_id
        and source["filename"] == path
        and all(
            hit["source_id"] == source_id and hit["source_content_hash"] == digest
            for hit in matches
        ),
        f"Search citation does not match the current source {path}",
    )
    ordered = sorted(
        matches, key=lambda hit: hit["metadata"]["location"]["character_start"]
    )
    return (source_id, digest), [hit["text"] for hit in ordered]


def signatures(
    server: ServerApiClient,
    documents: dict[str, tuple[str, date]],
    hits: dict[str, list[dict[str, Any]]],
    original_documents: DocumentProofs | None = None,
) -> tuple[
    dict[tuple[str, date], dict[str, str]],
    set[tuple[str, str]],
    DocumentProofs,
]:
    records = {}
    citations: set[tuple[str, str]] = set()
    verified: DocumentProofs = {}
    for path, (name, when) in documents.items():
        version, chunks = source_chunks(server, path, hits)
        if original_documents is None:
            document = "\n".join(chunks)
            require(f"Slice: {when}" in document, f"Wrong slice date in {path}")
            pointers = evidence_pointers(document)
        else:
            # Search returns ranked excerpts. Bind the already verified document
            # citations by content hash, then re-read the sealed artifacts.
            original_version, pointers = original_documents[path]
            require(
                version == original_version,
                f"Lens cited a different document version for {path}",
            )
        verified[path] = (version, pointers)
        sections = SECTION_COLUMNS[name]
        require(
            pointers.keys() == sections.keys(),
            f"Unexpected evidence sections in {path}",
        )
        values = {}
        for section, columns in sections.items():
            pointer = pointers[section]
            rows = read_evidence(server, pointer, columns)
            fields = columns[1:] if section == "stock" else columns
            values[section] = ",".join(
                ":".join(str(row[field]) for field in fields) for row in rows
            )
            citations.add((pointer.evidence_id, pointer.logical_result_hash))
        records[name, when] = values
    return records, citations, verified


def run(
    server: ServerApiClient,
    management: ServerApiClient,
    matrix: MatrixClient,
    matrix_management: MatrixClient,
) -> list[str]:
    def ready() -> bool | None:
        if not matrix.healthz():
            return None
        try:
            version = matrix.version()
        except MatrixError as error:
            if error.status is None:
                return None
            raise
        if version.server_compatibility != "exact":
            return None
        require(
            version.version == "1.6.0" and version.server_version == "1.6.0",
            "Expected Matrix and Server 1.6.0",
        )
        return True

    wait_for("Matrix with exact Server compatibility", ready)
    print("Synchronizing the fictional policy folder", file=sys.stderr)
    policies = synchronize_policies(matrix, matrix_management, server, management)
    print("Capturing PostgreSQL and DynamoDB slices", file=sys.stderr)
    documents = capture_documents(matrix)
    print("Building and checking the hash index", file=sys.stderr)
    build_hash(server)
    hits = search(server, HASH_QUERY, semantic=False)
    records, citations, verified = signatures(server, documents, hits)
    require(len(citations) == 6, "Hash evidence coverage mismatch")

    print(
        "Checking that a changed capture preserves the first publication",
        file=sys.stderr,
    )
    verify_changed_slice(matrix)
    print("Building and checking the Lens index", file=sys.stderr)
    enroll_lens(server, management)
    topics = {
        "production-slices": "kiln press production work orders",
        "stock-slices": "ceramic stock arrivals inventory",
    }
    queries = {
        path: f"Recorded {topics[name]} as of {when}"
        for path, (name, when) in documents.items()
    }
    queries[policies["handling.md"]] = "Where should broken pottery be isolated?"
    queries[policies["dispatch.md"]] = (
        "What do workers do before a shipment is collected?"
    )
    semantic_hits = {}
    for path, query in queries.items():
        matches = search(server, query, semantic=True)
        semantic_hits[path] = matches.get(path, [])
    semantic_records, semantic_citations, _ = signatures(
        server, documents, semantic_hits, verified
    )
    require(
        (semantic_records, semantic_citations) == (records, citations),
        "Lens changed the resolved evidence",
    )
    phrases = {"handling.md": "violet bin", "dispatch.md": "amber dispatch board"}
    for name, path in policies.items():
        (_, digest), chunks = source_chunks(server, path, semantic_hits)
        require(
            any(phrases[name] in chunk for chunk in chunks),
            f"Missing cited policy text for {name}",
        )
        expected = hashlib.sha256(
            (FIXTURES / "folder" / "updated" / name)
            .read_text(encoding="utf-8")
            .encode("utf-8")
        ).hexdigest()
        require(digest == expected, f"Server did not index the updated bytes of {name}")

    lines = [
        "folder initial=handling.md,retired.md updated=dispatch.md,handling.md deleted=retired.md"
    ]
    for when in DATES:
        production = records["production-slices", when]
        orders, stations = production["orders"], production["stations"]
        lines.append(f"postgres {when} stations={stations} orders={orders}")
    for when in DATES:
        stock = records["stock-slices", when]["stock"]
        lines.append(f"dynamodb {when} stock={stock}")
    lines.extend(
        f"refused {name}={HISTORY_REQUIRED}"
        for name in ("no-history", "unbounded-join")
    )
    lines.append(f"refused changed-slice={SLICE_CHANGED}")
    lines.append(
        f"hash slice-documents={len(documents)} sealed-sections={len(citations)}"
    )
    lines.append(
        f"lens policy-documents={len(policies)} slice-documents={len(documents)} "
        f"sealed-sections={len(semantic_citations)}"
    )
    return lines


def main() -> None:
    def connect(role: str) -> ServerApiClient:
        return ServerApiClient(
            ClientOptions(
                "https://server:8080",
                ca_bundle_file=os.environ.get(
                    "MUNARIUM_CA_BUNDLE_FILE", "/trust/ca.crt"
                ),
                token=os.environ[role],
                uid="slice-demo",
                request_timeout=180,
            )
        )

    server = connect("DEMO_SERVER_RW")
    management = connect("DEMO_SERVER_MGMT")
    try:
        with (
            MatrixClient(
                "https://dynamodb:8180",
                token=os.environ["DEMO_MATRIX_RW"],
                ca_bundle_file="/trust/ca.crt",
            ) as matrix,
            MatrixClient(
                "https://dynamodb:8180",
                token=os.environ["DEMO_MATRIX_MGMT"],
                ca_bundle_file="/trust/ca.crt",
            ) as matrix_mgmt,
        ):
            print("\n".join(run(server, management, matrix, matrix_mgmt)))
    finally:
        server.close()
        management.close()


if __name__ == "__main__":
    main()
