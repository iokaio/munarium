# SPDX-License-Identifier: Apache-2.0
"""Compare an authorized pinned-index hit with the active version and source metadata."""

import argparse
import importlib.util
import os
from pathlib import Path
from urllib.parse import quote


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--collection", required=True)
    parser.add_argument("--old-index", required=True)
    parser.add_argument("--source-path", required=True)
    parser.add_argument("--query", required=True)
    parser.add_argument("--old-text", required=True)
    parser.add_argument("--new-text", required=True)
    parser.add_argument("--level", type=int, default=0)
    parser.add_argument("--compartment", action="append", default=[])
    args = parser.parse_args()
    management = os.environ.get("LAB_SERVER_MGMT")
    read_write = os.environ.get("LAB_SERVER_RW")
    if not management or not read_write:
        parser.error("set LAB_SERVER_MGMT and LAB_SERVER_RW in the environment")
    path = Path(__file__).resolve().parent.parent / "example" / "grade.py"
    spec = importlib.util.spec_from_file_location("example_grader", path)
    grade = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(grade)
    case = {"id": "history", "caller": {"level": args.level, "compartments": args.compartment}}
    token = grade.mint(args.base_url, management, case)
    selected = []
    for name, index in (("old", args.old_index), ("current", None)):
        body = {"query": args.query, "top_k": 100, "filter": {"collections": [args.collection]}}
        if index:
            body["index_version"] = index
        status, result = grade.call(args.base_url, token, "POST", "/v1/search", body)
        matches = [hit for hit in result.get("hits", []) if hit.get("source_path") == args.source_path]
        if status != 200 or len(matches) != 1:
            raise SystemExit(f"{name}: expected one matching hit, got status {status} and {len(matches)} hits")
        hit = matches[0]
        print(f"{name}: index={result['envelope']['index_version']} hash={hit['source_content_hash']}")
        print(hit["text"])
        selected.append((result["envelope"]["index_version"], hit))
    (old_index, old), (current_index, current) = selected
    status, source = grade.call(args.base_url, read_write, "GET", "/v1/sources/" + quote(current["source_id"], safe=""), uid="history-check")
    passed = (old_index == args.old_index and current_index != old_index
              and args.old_text in old["text"] and args.new_text in current["text"]
              and old["source_content_hash"] != current["source_content_hash"]
              and status == 200 and source.get("content_hash") == current["source_content_hash"])
    print(f"source metadata hash: {source.get('content_hash')} (GET returns metadata, not bytes)")
    print("retained index history:", "PASS" if passed else "FAIL")
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
