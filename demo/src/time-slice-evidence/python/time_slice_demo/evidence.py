# SPDX-License-Identifier: Apache-2.0
"""Read the evidence pointers published in Matrix's Markdown."""

import re
from dataclasses import dataclass

_HEADING = re.compile(r"^## ([a-z]+)[ \t]*\r?$", re.MULTILINE)
_LABEL = re.compile(r"^(?:Evidence|Logical result hash):", re.MULTILINE)
_PROVENANCE = re.compile(
    r"^Evidence: (ev-[a-z0-9]+)[ \t]*\r?\n"
    r"Logical result hash: (sha256:[a-f0-9]{64})[ \t]*\r?$",
    re.MULTILINE,
)


@dataclass(frozen=True)
class EvidencePointer:
    evidence_id: str
    logical_result_hash: str


def evidence_pointers(markdown: str) -> dict[str, EvidencePointer]:
    """Bind each complete citation to its own section heading."""
    headings = list(_HEADING.finditer(markdown))
    pointers: dict[str, EvidencePointer] = {}
    for index, heading in enumerate(headings):
        end = (
            headings[index + 1].start() if index + 1 < len(headings) else len(markdown)
        )
        matches = list(_PROVENANCE.finditer(markdown, heading.end(), end))
        name = heading[1]
        if name in pointers or len(matches) != 1:
            raise ValueError(f"Expected one citation in section {name}")
        pointers[name] = EvidencePointer(*matches[0].groups())
    if not pointers or len(_LABEL.findall(markdown)) != 2 * len(pointers):
        raise ValueError("Markdown has missing or malformed sealed evidence provenance")
    if len({pointer.evidence_id for pointer in pointers.values()}) != len(pointers):
        raise ValueError("Markdown reuses a sealed evidence ID")
    return pointers
