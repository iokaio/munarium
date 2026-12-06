# SPDX-License-Identifier: Apache-2.0
"""Check tenant, level, compartment, source provenance and per-user audit."""

import argparse
import importlib.util
import os
from pathlib import Path
import time
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", required=True)
    args = parser.parse_args()
    management = os.environ.get("LAB_SERVER_MGMT")
    other = os.environ.get("LAB_OTHER_TENANT_RW")
    if not management or not other:
        parser.error("set LAB_SERVER_MGMT and LAB_OTHER_TENANT_RW in the environment")
    path = Path(__file__).resolve().parent.parent / "example" / "grade.py"
    spec = importlib.util.spec_from_file_location("example_grader", path)
    grade = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(grade)
    checks = []
    source_id = None
    suffix = uuid.uuid4().hex[:12]
    for label, level, compartments in (("level0", 0, []), ("no-compartment", 1, []), ("cleared", 1, ["support"])):
        case = {"id": label + "-" + suffix, "caller": {"level": level, "compartments": compartments}, "ask": "What happened in ticket 201?"}
        capability = grade.mint(args.base_url, management, case)
        status, session = grade.call(args.base_url, capability, "POST", "/v1/runbooks/integration-governance@1/sessions", {})
        if label != "cleared":
            checks.append((label + " denied", status == 403))
            continue
        checks.append(("cleared session", status == 200))
        if status != 200:
            continue
        status, turn = grade.call(args.base_url, capability, "POST", "/v1/sessions/" + session["session_id"] + "/turns", {"query": case["ask"], "complete": False})
        hits = turn.get("hits", []) if status == 200 else []
        checks.append(("cleared retrieval with source", bool(hits and hits[0].get("source_id") and hits[0].get("source_content_hash"))))
        if hits:
            source_id = hits[0].get("source_id")
    for name, path in (("collection", "/v1/collections/integration-restricted"), ("source", "/v1/sources/" + (source_id or "missing"))):
        own_status, _ = grade.call(args.base_url, management, "GET", path, uid="lab-auditor")
        status, _ = grade.call(args.base_url, other, "GET", path, uid="other-tenant-user")
        checks.append(("other tenant denied " + name, bool(source_id) and own_status == 200 and status == 404))
    found = False
    audit_uid = "grader-cleared-" + suffix
    for _ in range(20):
        status, audit = grade.call(args.base_url, management, "GET", "/v1/reports/audit?uid=" + audit_uid + "&limit=20", uid="lab-auditor")
        entries = audit.get("entries", []) if status == 200 else []
        found = any("/turns" in e.get("method", "") and e.get("uid") == audit_uid for e in entries)
        if found:
            break
        time.sleep(0.25)
    checks.append(("per-user turn audit", found))
    for label, passed in checks:
        print(f"{label}: {'PASS' if passed else 'FAIL'}")
    return 0 if all(passed for _, passed in checks) else 1


if __name__ == "__main__":
    raise SystemExit(main())
