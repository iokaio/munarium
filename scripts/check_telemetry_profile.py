# SPDX-License-Identifier: Apache-2.0
"""Compare the workspace copies and the status table in the operator guide."""

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PRODUCTS = ("server", "matrix", "lens")


def check(root: Path) -> list[str]:
    errors = []
    try:
        copies = {
            product: (root / product / "telemetry-profile.json").read_bytes()
            for product in PRODUCTS
        }
        for product in PRODUCTS[1:]:
            if copies[product] != copies["server"]:
                errors.append(f"{product}/telemetry-profile.json differs from server")
        profile = json.loads(copies["server"])
        if type(profile["version"]) is not int or profile["version"] != 1:
            errors.append("expected telemetry profile version 1")
        guide = (root / "docs/reference/telemetry-profile.md").read_text(encoding="utf-8")
        allowed = {"met", "T2", "T3", "T4", "T5", "T6", "T7"}
        if profile["products"] != list(PRODUCTS):
            errors.append("unexpected product columns")
        if not profile["rules"]:
            errors.append("no rules")
        for rule, states in profile["rules"].items():
            if len(states) != len(PRODUCTS) or not set(states) <= allowed:
                errors.append(f"{rule} needs one status per product")
            row = "| " + " | ".join([f"`{rule}`", *states]) + " |"
            if sum(line.startswith(row) for line in guide.splitlines()) != 1:
                errors.append(f"missing, repeated or stale guide row for {rule}")
        documented = {
            line.split("|")[1].strip().strip("`")
            for line in guide.splitlines() if line.startswith("| `")
        }
        if documented != set(profile["rules"]):
            errors.append("rules differ from the guide")
        for rule, status in profile["server_only"].items():
            if status not in allowed or f"| {rule} | {status} |" not in guide:
                errors.append(f"missing or stale server rule {rule}")
        for product in PRODUCTS:
            for span in profile["spans"][product]:
                if f"`{span}`" not in guide:
                    errors.append(f"missing span {span}")
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as exc:
        errors.append(str(exc))
    return errors


if __name__ == "__main__":
    problems = check(ROOT)
    for problem in problems:
        print(problem, file=sys.stderr)
    sys.exit(bool(problems))
