# SPDX-License-Identifier: Apache-2.0
"""Grade persisted retrieval results against the offline evidence key."""

from pathlib import Path

PHASES = ("hash", "semantic", "rerank", "rollback")
TOP_K = 5


def rows(path: Path, fields: int) -> list[list[str]]:
    result = [
        line.split("\t")
        for line in path.read_text(encoding="utf-8-sig").splitlines()
        if line and not line.startswith("#")
    ]
    if any(len(row) != fields for row in result) or len(
        {row[0] for row in result}
    ) != len(result):
        raise ValueError(f"Invalid fixture rows in {path.name}")
    return result


def rank(hits: list[dict[str, str]], source: str, excerpt: str) -> int:
    return next(
        (
            position
            for position, hit in enumerate(hits, 1)
            if hit["source_path"].split("/")[-1] == source and excerpt in hit["text"]
        ),
        0,
    )


def table(
    results: dict[str, dict[str, list[dict[str, str]]]], key: list[list[str]]
) -> str:
    cases = {case for case, _, _ in key}
    if set(results) != set(PHASES) or any(
        set(results[phase]) != cases for phase in PHASES
    ):
        raise ValueError("Evidence does not cover all evaluation cases and phases")
    if results["rollback"] != results["hash"]:
        raise ValueError("Rollback evidence differs from hash evidence")
    lines = ["Case | Expected passage | Hash | Semantic | Rerank | Rollback"]
    ranks: dict[str, list[int]] = {phase: [] for phase in PHASES}
    for case, source, excerpt in key:
        values = [rank(results[phase][case], source, excerpt) for phase in PHASES]
        for phase, value in zip(PHASES, values, strict=True):
            ranks[phase].append(value)
        lines.append(
            " | ".join(
                [case, source, *(str(value) if value else "-" for value in values)]
            )
        )
    for k in (1, TOP_K):
        counts = [sum(0 < value <= k for value in ranks[phase]) for phase in PHASES]
        lines.append(f"Top-{k} hits | /{len(key)} | " + " | ".join(map(str, counts)))
    return "\n".join(lines)
