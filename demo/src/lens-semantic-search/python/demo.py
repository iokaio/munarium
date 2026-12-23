# SPDX-License-Identifier: Apache-2.0
"""Run the local Server and Lens lifecycle using the published REST client."""

import base64
import hashlib
import json
import os
import sys
import time
import uuid
from pathlib import Path
from typing import Any

from munarium_client import ApiRequest, ClientOptions, MunariumError, ServerApiClient

from scoring import PHASES, TOP_K, rows, table

FIXTURES = Path("/fixtures")
COLLECTION_SHAPE = "support-documents@1"
EMBED = "gte-modernbert-base-int8"
RERANK = "gte-reranker-modernbert-base-int8"


def require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def client(token_variable: str) -> ServerApiClient:
    return ServerApiClient(
        ClientOptions(
            os.environ["MUNARIUM_REST_URL"],
            ca_bundle_file=os.environ.get("MUNARIUM_CA_BUNDLE_FILE", "/trust/ca.crt"),
            token=os.environ[token_variable],
            uid="lens-demo",
        )
    )


def wait_for_server(api: ServerApiClient) -> None:
    for _ in range(90):
        try:
            api.readyz()
        except MunariumError:
            time.sleep(1)
        else:
            require(
                api.version_info().json()["version"] == "1.6.0", "Expected Server 1.6.0"
            )
            return
    raise RuntimeError("Server readiness timed out")


def build(api: ServerApiClient, collection: str, kind: str) -> dict[str, Any]:
    job = api.enqueue_job(
        ApiRequest.json({"kind": kind, "collection_id": collection})
    ).json()
    for _ in range(180):
        state = api.get_job(ApiRequest(path={"job_id": job["job_id"]})).json()
        if state["state"] == "succeeded":
            return dict(state["result"])
        require(
            state["state"] in {"pending", "running"}, f"{kind} build failed: {state}"
        )
        time.sleep(1)
    raise RuntimeError(f"Timed out waiting for {kind} job {job['job_id']}")


def binding(
    api: ServerApiClient, collection: str, revision: int, *, rerank: bool, shadow: bool
) -> int:
    request: dict[str, Any] = {
        "expected_revision": revision,
        "provider_config": "support-lens",
        "embedding": {"model": EMBED},
        "shadow": {"semantic_index": shadow, "rerank": shadow},
        "timeout_ms": 30000,
    }
    if rerank:
        request["rerank"] = {"model": RERANK, "max_candidates": 5}
    return int(
        api.put_inference(ApiRequest.json(request, path={"id": collection})).json()[
            "revision"
        ]
    )


def search(
    api: ServerApiClient, collection: str, text: str, index: str, stages: set[str]
) -> list[dict[str, str]]:
    response = api.hybrid_search(
        ApiRequest.json(
            {
                "query": text,
                "filter": {"collections": [collection]},
                "top_k": TOP_K,
                "disclose_execution": True,
            }
        )
    ).json()
    envelope = response["envelope"]
    require(envelope["index_version"] == index, "Unexpected serving index")
    receipts = response["execution"].get("stages", [])
    require(
        {receipt["stage"] for receipt in receipts} == stages,
        "Unexpected inference stages",
    )
    for receipt in receipts:
        require(
            receipt["applied"] and receipt["state"] == "ready",
            f"Stage failed: {receipt}",
        )
        if receipt["stage"] == "reranking":
            require(receipt["scored"] > 0, "Reranker scored no candidates")
    if stages:
        require(
            envelope["provider_fingerprint"].endswith("/768"), "Expected 768 dimensions"
        )
    hits = [
        {
            key: hit[key]
            for key in (
                "chunk_id",
                "source_id",
                "source_path",
                "source_content_hash",
                "text",
            )
        }
        for hit in response["hits"]
    ]
    require(len(hits) == TOP_K, "Incomplete retrieval head")
    return hits


def run(api: ServerApiClient, control: ServerApiClient) -> None:
    wait_for_server(api)
    collection_name = "support-" + uuid.uuid4().hex[:12]
    print(f"Collection {collection_name}", file=sys.stderr)
    api.apply_shape(
        ApiRequest(
            body=(FIXTURES / "shape.yaml").read_bytes(), content_type="text/yaml"
        )
    )
    collection = api.create_collection(
        ApiRequest.json({"name": collection_name, "shape_ref": COLLECTION_SHAPE})
    ).json()["id"]
    documents = rows(FIXTURES / "corpus.tsv", 2)
    questions = rows(FIXTURES / "questions.tsv", 2)
    require(
        len(documents) == 14 and len(questions) == 12, "Unexpected default fixture size"
    )
    sources = []
    for filename, passage in documents:
        content = passage.encode()
        digest = hashlib.sha256(content).hexdigest()
        uploaded = api.ingest_file(
            ApiRequest.json(
                {
                    "filename": "lens-support/" + filename,
                    "media_type": "text/plain",
                    "content_base64": base64.b64encode(content).decode(),
                    "sha256": digest,
                    "collections": [collection_name],
                }
            )
        ).json()
        require(
            not uploaded.get("error")
            and uploaded["sha256"] == digest
            and uploaded["bound_to"] == [collection_name],
            f"Ingest did not verify: {filename}",
        )
        sources.append(uploaded["source_id"])
    print("Building hash index", file=sys.stderr)
    result = build(api, collection, "direct")
    require(result["committed"], "Hash build did not commit")
    hash_index = result["index_version_id"]
    for source in sources:
        stored = api.get_source(ApiRequest(path={"source_id": source})).json()
        require(stored["extraction_status"] == "ok", "Source extraction failed")
    verified = api.verify_artifacts(
        ApiRequest(path={"index_version_id": hash_index})
    ).json()
    require(
        verified["results"] and all(item["verified"] for item in verified["results"]),
        "Hash artifact verification failed",
    )
    activated = api.activate_collection_index(
        ApiRequest.json(
            {
                "index_version_id": hash_index,
                "expected_active": result["expected_active"],
            },
            path={"collection_id": collection},
        )
    ).json()
    require(activated["active"] == hash_index, "Hash index is not active")

    def evaluate(index: str, stages: set[str]) -> dict[str, list[dict[str, str]]]:
        return {
            case: search(api, collection, text, index, stages)
            for case, text in questions
        }

    baseline = evaluate(hash_index, set())
    api.apply_provider(
        ApiRequest(
            body=(FIXTURES / "provider.yaml").read_bytes(), content_type="text/yaml"
        )
    )
    probe_request = ApiRequest(path={"name": "support-lens"})
    for _ in range(12):
        probe = control.probe_provider(probe_request).json()
        if probe["passed"]:
            break
        time.sleep(5)
    require(
        probe["passed"] and probe["embed_dimensions"] == 768,
        f"Lens probe failed: {probe}",
    )
    print(
        "Lens probe passed at 768 dimensions; building semantic index", file=sys.stderr
    )
    binding(control, collection, 0, rerank=True, shadow=True)
    semantic = build(api, collection, "semantic")
    require(
        semantic["complete"]
        and semantic["vectors"] == semantic["chunks"] == len(documents),
        "Semantic build did not cover every passage",
    )
    semantic_index = semantic["index_version_id"]
    require(semantic_index != hash_index, "Expected a separate semantic index")
    inference_path = {"id": collection}
    for case, question in questions[:2]:
        require(
            search(api, collection, question, hash_index, set()) == baseline[case],
            "Shadow changed serving results",
        )
        for _ in range(60):
            state = control.get_inference(ApiRequest(path=inference_path)).json()
            attempts = sum(
                u["attempts"] for u in state["usage"] if u["purpose"] == "shadow"
            )
            if attempts >= (int(case) * 2):
                break
            time.sleep(1)
        else:
            raise RuntimeError(f"Shadow attempts missing for {case}")

    def transition(enroll: bool, current_revision: int) -> int:
        action = control.enroll_inference if enroll else control.rollback_inference
        state = action(
            ApiRequest.json(
                {"expected_revision": current_revision}, path=inference_path
            )
        ).json()
        require(
            state["state"] == ("enrolled" if enroll else "rolled_back")
            and state["active_index_id"] == (semantic_index if enroll else hash_index)
            and state["prior_index_id"] == hash_index,
            "Inference transition selected the wrong index",
        )
        return int(state["revision"])

    built = control.get_inference(ApiRequest(path=inference_path)).json()
    require(
        built["active_index_id"] == hash_index
        and built["semantic_index_id"] == semantic_index
        and built["semantic_chunks"] == built["semantic_vectors"] == len(documents),
        "Semantic index changed before enrollment",
    )
    revision = binding(
        control, collection, built["revision"], rerank=False, shadow=False
    )
    print("Evaluating enrolled semantic index", file=sys.stderr)
    revision = transition(True, revision)
    try:
        semantic_hits = evaluate(semantic_index, {"embedding"})
    finally:
        revision = transition(False, revision)

    revision = binding(control, collection, revision, rerank=True, shadow=False)
    print("Evaluating the same index with Lens reranking", file=sys.stderr)
    revision = transition(True, revision)
    try:
        reranked_hits = evaluate(semantic_index, {"embedding", "reranking"})
    finally:
        transition(False, revision)

    restored = evaluate(hash_index, set())
    require(restored == baseline, "Rollback did not restore every ordered hash result")
    print("Hash index and ordered results restored", file=sys.stderr)
    print(
        json.dumps(
            dict(
                zip(
                    PHASES,
                    (baseline, semantic_hits, reranked_hits, restored),
                    strict=True,
                )
            )
        )
    )


def main() -> None:
    if sys.argv[1:] == ["score"]:
        print(table(json.load(sys.stdin), rows(Path("/oracle/answers.tsv"), 3)))
    elif sys.argv[1:] == ["run"]:
        rw = client("MUNARIUM_TOKEN")
        mgmt = client("MUNARIUM_MGMT_TOKEN")
        try:
            run(rw, mgmt)
        finally:
            mgmt.close()
            rw.close()
    else:
        raise SystemExit("Use run or score")


if __name__ == "__main__":
    main()
