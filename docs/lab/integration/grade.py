# SPDX-License-Identifier: Apache-2.0
"""Grade retrieval evidence with the adjacent lab's grader and time each turn."""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import sys
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--key", type=Path, default=Path(__file__).with_name("answer-key.json"))
    parser.add_argument("--pause", type=float, default=0, help="seconds between cases, outside timed requests")
    args = parser.parse_args()
    if args.pause < 0:
        parser.error("pause cannot be negative")
    token = os.environ.get("LAB_SERVER_MGMT")
    if not token:
        parser.error("set LAB_SERVER_MGMT in the environment")
    module_path = Path(__file__).resolve().parent.parent / "example" / "grade.py"
    spec = importlib.util.spec_from_file_location("example_grader", module_path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    cases = json.loads(args.key.read_text(encoding="utf-8"))
    results = []
    for case in cases["cases"]:
        capability = module.mint(args.base_url, token, case)
        start = time.perf_counter()
        turn, error = module.run_turn(args.base_url, capability, cases["runbook"], case, False, None)
        elapsed_ms = (time.perf_counter() - start) * 1000
        if error:
            results.append({"id": case["id"], "error": error, "elapsed_ms": elapsed_ms})
            print(f"{case['id']}: request failed")
            continue
        grade = module.grade_case(case, turn, False)
        paths = grade["hits"]
        expected = set(case["expect"].get("cite_any", []))
        rank = next((i for i, path in enumerate(paths, 1) if path in expected), None)
        passed = module.verdict(grade["evidence"], allow_none=False) == "PASS"
        results.append({"id": case["id"], "passed": passed, "rank": rank,
                        "elapsed_ms": elapsed_ms, "hits": paths})
        print(f"{case['id']}: {'PASS' if passed else 'FAIL'} rank={rank} ms={elapsed_ms:.1f}")
        if args.pause:
            time.sleep(args.pause)
    args.out.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    timings = sorted(row["elapsed_ms"] for row in results)
    if timings:
        for percentile in (50, 95):
            index = max(0, (len(timings) * percentile + 99) // 100 - 1)
            print(f"p{percentile}: {timings[index]:.1f} ms (session and turn)")
    print("Evidence only; no answer completion was requested.")
    return 0 if all(row.get("passed") for row in results) else 1


if __name__ == "__main__":
    sys.exit(main())
