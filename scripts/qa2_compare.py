# SPDX-License-Identifier: Apache-2.0
"""Grade saved QA2 runs or compare paired grades. Only this side opens the answer key."""

import argparse
import json
from pathlib import Path
import re
import sys

import frozen_eval
from frozen_eval import digest, envelope, require, seal, source_identity
import qa1_benchmark as qa1
from qa2_baseline import BUNDLE, byte_id, incomplete, load_inputs, save


def grade(record, raw):
    envelope(record, "qa2_run")
    require(record.get("arm") in ("baseline", "server"), "unknown arm")
    require(record.get("raw") == digest(raw), "raw identity mismatch")
    require(isinstance(record.get("recipe"), str) and frozen_eval.ID.fullmatch(record["recipe"]),
            "invalid recipe identity")
    require(isinstance(record.get("commit"), str) and re.fullmatch("[0-9a-f]{40}", record["commit"])
            and isinstance(record.get("runtime"), str) and record["runtime"].strip(),
            "missing commit or runtime")
    require(record.get("responder") in ("evidence", "fixed-v1"), "unknown responder")
    _, _, recipe_id, inputs = load_inputs(BUNDLE)
    if record["arm"] == "baseline":
        require(record["recipe"] == recipe_id, "baseline recipe mismatch")
    for field, value in inputs.items():
        require(digest(record.get(field)) == digest(value), f"{field} mismatch")
    for field, value in incomplete(inputs["cases"], raw).items():
        require(record.get(field) == value, f"{field} mismatch")
    key_path = BUNDLE / "answer-keys" / "answer-key.json"
    key = qa1._read_json(key_path)
    scorecard = qa1.grade_results(key, raw)
    for row in raw["rows"]:
        turn = row.get("turn")
        if record["responder"] == "evidence" and isinstance(turn, dict):
            require(turn.get("completion") is None, "completion without responder")
    projected = [{k: c[k] for k in ("id", "ask", "caller")} for c in key["cases"]]
    require(digest(projected) == digest(inputs["cases"]), "key cases mismatch")
    grader = digest([source_identity(Path(path)) for path in
                     (qa1.__file__, frozen_eval.__file__, frozen_eval.GRADER_PATH)])
    return seal("qa2_grade", record=record, raw=raw, scorecard=scorecard,
                key=byte_id(key_path.read_bytes()), grader=grader)


def compare(left, right):
    result = {}
    rows = {}
    for arm, receipt in (("baseline", left), ("server", right)):
        envelope(receipt, "qa2_grade")
        record = receipt.get("record")
        require(isinstance(record, dict) and record.get("arm") == arm, f"expected {arm} arm")
        verified = grade(record, receipt.get("raw"))
        for field in ("key", "grader", "scorecard"):
            require(digest(receipt.get(field)) == digest(verified[field]), f"{field} mismatch")
        require(record["responder"] == left["record"]["responder"], "responder mismatch")
        score = receipt["scorecard"]
        saved = {row["id"] for row in receipt["raw"]["rows"]}
        rows[arm] = {c["id"]: c for c in score["cases"]}
        result[arm] = {
            "recipe": record["recipe"], "run_id": score["run_id"],
            "planned": len(score["cases"]),
            "executed": sum(c["status"] in {"completed", "abstained"} for c in score["cases"]),
            "missing": [i for i in rows[arm] if i not in saved],
            "summary": score["summary"], "measures": score["measures"],
        }
    fields = ("status", "reason", "evidence_outcome", "answer_outcome", "outcome")
    result["cases"] = [
        {"id": i, **{arm: {k: cases[i][k] for k in fields} for arm, cases in rows.items()}}
        for i in rows["baseline"]
    ]
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("grade").add_argument("directory", type=Path)
    pair = commands.add_parser("compare")
    pair.add_argument("baseline", type=Path)
    pair.add_argument("server", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "grade":
            path = args.directory
            receipt = grade(qa1._read_json(path / "record.json"), qa1._read_json(path / "raw.json"))
            save(path / "graded.json", receipt)
        else:
            result = compare(qa1._read_json(args.baseline), qa1._read_json(args.server))
            sys.stdout.buffer.write((json.dumps(result, sort_keys=True) + "\n").encode())
    except (OSError, ValueError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
