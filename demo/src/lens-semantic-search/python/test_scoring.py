# SPDX-License-Identifier: Apache-2.0
import pytest

from scoring import PHASES, rank, table


def test_rank_requires_matching_source_and_excerpt() -> None:
    hits = [
        {"source_path": "demo/wanted.txt", "text": "unrelated"},
        {"source_path": "demo/other.txt", "text": "expected excerpt"},
        {"source_path": "demo/wanted.txt", "text": "the expected excerpt"},
    ]
    assert rank(hits, "wanted.txt", "expected excerpt") == 3
    assert rank(hits, "wanted.txt", "missing") == 0


def test_comparison_and_rollback() -> None:
    hit = {"source_path": "demo/wanted.txt", "text": "expected excerpt"}
    report: dict[str, dict[str, list[dict[str, str]]]] = {
        phase: {"01": []} for phase in PHASES
    }
    report["semantic"]["01"] = [hit]
    assert table(report, [["01", "wanted.txt", "expected excerpt"]]).splitlines()[
        1:
    ] == [
        "01 | wanted.txt | - | 1 | - | -",
        "Top-1 hits | /1 | 0 | 1 | 0 | 0",
        "Top-5 hits | /1 | 0 | 1 | 0 | 0",
    ]
    report["rollback"]["01"] = [hit]
    with pytest.raises(ValueError, match="Rollback"):
        table(report, [["01", "wanted.txt", "expected excerpt"]])
