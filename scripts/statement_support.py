# SPDX-License-Identifier: Apache-2.0
"""Grade complete recorded relevance scores against the frozen measuring split."""

import argparse
import hashlib
import json
import math
from pathlib import Path
import sys


CASES = Path(__file__).resolve().parents[1] / "docs/benchmark/statement-support/cases.json"
DIGEST = "293eb6259a181e96c635fe9bc68b36153a94d51aa0857d76715f706fb9f241aa"


def unique(items):
    data = dict(items)
    if len(data) != len(items):
        raise ValueError("duplicate score id")
    return data


def grade(scores, weak, supported):
    if not (math.isfinite(weak) and math.isfinite(supported) and weak < supported):
        raise ValueError("limits must be finite and weak below supported")
    raw = CASES.read_text(encoding="utf-8").encode()
    if hashlib.sha256(raw).hexdigest() != DIGEST:
        raise ValueError("frozen set changed")
    rows = [r for r in json.loads(raw) if r["split"] == "measure"]
    if not isinstance(scores, dict) or set(scores) != {r["id"] for r in rows}:
        raise ValueError("supply exactly the measuring ids")
    if any(type(v) not in (int, float) or not math.isfinite(v) for v in scores.values()):
        raise ValueError("every measure needs one finite score")
    negatives = [scores[r["id"]] for r in rows if r["label"] == "unsupported"]
    positives = [scores[r["id"]] for r in rows if r["label"] == "supported"]
    false_support = sum(v >= supported for v in negatives) / len(negatives)
    retained = sum(v >= weak for v in positives) / len(positives)
    return {
        "sha256": DIGEST, "weak": weak, "supported": supported,
        "unsupported_cases": len(negatives), "supported_cases": len(positives),
        "false_support": false_support, "retained_support": retained,
        "outcome": "pass" if false_support <= 0.05 and retained >= 0.8 else "miss",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scores", type=Path)
    parser.add_argument("--weak", type=float, required=True)
    parser.add_argument("--supported", type=float, required=True)
    args = parser.parse_args()
    try:
        scores = json.loads(args.scores.read_text(encoding="utf-8"), object_pairs_hook=unique)
        result = grade(scores, args.weak, args.supported)
    except (ValueError, OSError, OverflowError) as error:
        parser.error(str(error))
    print(json.dumps(result, sort_keys=True))
    return 0 if result["outcome"] == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
