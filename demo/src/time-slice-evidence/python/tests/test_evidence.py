# SPDX-License-Identifier: Apache-2.0
import pytest

from time_slice_demo.evidence import EvidencePointer, evidence_pointers

HASH = "sha256:" + "a" * 64


def test_reads_matrix_markdown_by_heading() -> None:
    first = f"## stations\r\nEvidence: ev-a1  \r\nLogical result hash: {HASH}  \r\n"
    second = f"## orders\nEvidence: ev-b2\nLogical result hash: {HASH}\n"
    assert evidence_pointers(second + first) == {
        "stations": EvidencePointer("ev-a1", HASH),
        "orders": EvidencePointer("ev-b2", HASH),
    }


def test_refuses_missing_hash_and_duplicate_id() -> None:
    section = f"Evidence: ev-a1\nLogical result hash: {HASH}\n"
    with pytest.raises(ValueError, match="malformed"):
        evidence_pointers("## stations\n" + section + "Evidence: ev-b2\n")
    with pytest.raises(ValueError, match="reuses"):
        evidence_pointers("## stations\n" + section + "## orders\n" + section)


def test_a_missing_section_cannot_borrow_a_later_section_citation() -> None:
    with pytest.raises(ValueError, match="orders"):
        evidence_pointers(
            f"## orders\nEvidence: ev-a1\n## stations\nEvidence: ev-b2\nLogical result hash: {HASH}\n"
        )
