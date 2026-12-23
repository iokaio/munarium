#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Run the fictional loopback folder example after its Compose stack is ready."""

from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
MATRIX = "http://127.0.0.1:18190"
SERVER = "http://127.0.0.1:18091"


def request(
    base: str,
    path: str,
    token: str,
    *,
    body: bytes | None = None,
    content_type: str = "application/json",
) -> dict:
    headers = {"Authorization": f"Bearer {token}", "X-Munarium-Uid": "folder-evaluator"}
    if body is not None:
        headers["Content-Type"] = content_type
    req = urllib.request.Request(base + path, data=body, headers=headers)
    with urllib.request.urlopen(req, timeout=30) as response:
        return json.load(response)


def ready(base: str) -> None:
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(base + "/readyz", timeout=2) as response:
                if response.status == 200:
                    return
        except (OSError, urllib.error.HTTPError):
            time.sleep(1)
    raise RuntimeError(f"{base} did not become ready")


def main() -> None:
    ready(SERVER)
    ready(MATRIX)
    version = request(MATRIX, "/version", "folder-rw")
    if version.get("server_compatibility") != "exact":
        raise RuntimeError(
            "Matrix did not observe the expected Server version at startup"
        )
    shape = (HERE / "server-shape.yaml").read_bytes()
    runbook = (HERE / "server-runbook.yaml").read_bytes()
    source = (HERE / "folder.source.yaml").read_bytes()
    request(SERVER, "/v1/shapes", "folder-server", body=shape, content_type="text/yaml")
    validation = request(
        SERVER,
        "/v1/runbooks/validate",
        "folder-server",
        body=runbook,
        content_type="text/yaml",
    )
    if not validation.get("valid"):
        raise RuntimeError(
            f"Server rejected the fixture runbook: {validation.get('findings')}"
        )
    request(
        SERVER, "/v1/runbooks", "folder-server", body=runbook, content_type="text/yaml"
    )
    request(MATRIX, "/v1/assets", "folder-rw", body=source, content_type="text/yaml")
    queued = request(
        MATRIX, "/v1/document-sources/folder-demo/sync", "folder-rw", body=b""
    )
    if not queued.get("accepted"):
        raise RuntimeError("Matrix did not enqueue the document sync")
    deadline = time.monotonic() + 120
    while True:
        try:
            item = request(
                MATRIX,
                "/v1/document-sources/folder-demo/status?itemId=report.md",
                "folder-mgmt",
            )
            break
        except urllib.error.HTTPError as error:
            if error.code != 404 or time.monotonic() >= deadline:
                raise
            time.sleep(1)
    if not item["serverPath"].endswith("/report.md"):
        raise RuntimeError("Matrix returned an unexpected Server path")
    print("Matrix uploaded report.md and recorded its provenance.")

    run = request(SERVER, "/v1/runbooks/folder-demo/runs", "folder-server", body=b"")
    run_id = urllib.parse.quote(run["run_id"], safe="")
    status = request(SERVER, f"/v1/runs/{run_id}", "folder-server")
    approvals = [
        step
        for step in status["steps"]
        if step["name"] == "cutover:folder-documents"
        and step["state"] == "awaiting_approval"
    ]
    if status["state"] != "awaiting_approval" or len(approvals) != 1:
        raise RuntimeError(f"Index run did not reach the expected approval: {status}")
    request(
        SERVER,
        f"/v1/runs/{run_id}/steps/{approvals[0]['ordinal']}/approve",
        "folder-server",
        body=b"",
    )
    status = request(SERVER, f"/v1/runs/{run_id}", "folder-server")
    if status["state"] != "done":
        raise RuntimeError(f"Index run did not finish: {status}")
    session = request(
        SERVER, "/v1/runbooks/folder-demo@1/sessions", "folder-server", body=b""
    )
    session_id = urllib.parse.quote(session["session_id"], safe="")
    payload = json.dumps(
        {"query": "When is pump maintenance?", "complete": False}
    ).encode()
    result = request(
        SERVER, f"/v1/sessions/{session_id}/turns", "folder-server", body=payload
    )
    hits = [
        hit
        for hit in result.get("hits", [])
        if hit.get("source_path", "").endswith("/report.md")
        and "Tuesday" in hit.get("text", "")
    ]
    if not hits:
        raise RuntimeError("Search did not return the fictional maintenance report")
    print("Search returned report.md: pump maintenance is every Tuesday.")


if __name__ == "__main__":
    main()
