# SPDX-License-Identifier: Apache-2.0
"""The page-sequence rules behind ``evidence.all_rows`` and ``count_rows``.

One object checks one read of one sealed table, for the sync and the async
plane alike. It accepts a page only when the page continues the last one, and
it reports completion only on a page that is marked final and reaches the
total. Every other page raises, so a caller never sees part of a table.

Servers 1.5 and 1.6 can return wrong rows and a wrong count without an
error. During a rolling upgrade, one read can mix pages from old and new
replicas. For exact sealed rows and counts, use Server 1.7.0 or later on
every replica.
"""

from __future__ import annotations

from typing import Any

from ._errors import InvalidInputError, UnexpectedError
from .models import EvidenceRows

#: Rows requested per page unless the caller chooses. Every supported Server
#: serves this many; one that serves fewer still pages correctly, because the
#: next start follows the rows received.
DEFAULT_PAGE_SIZE = 1_000


def validate_wire_page(raw: Any) -> EvidenceRows:
    """Validate a decoded JSON evidence page using wire field names only."""
    if isinstance(raw, dict) and "from" not in raw and "from_" in raw:
        raw = {k: v for k, v in raw.items() if k != "from_"}
    return EvidenceRows.model_validate(raw)


class TableRead:
    """The position of one whole-table read."""

    def __init__(self, evidence_id: str, page_size: int | None) -> None:
        size = DEFAULT_PAGE_SIZE if page_size is None else page_size
        if isinstance(size, bool) or not isinstance(size, int) or size < 1:
            raise InvalidInputError("page_size must be an integer of at least 1")
        self.page_size = size
        #: Rows accepted so far, which is also the next page's start.
        self.next_from = 0
        self._evidence_id = evidence_id
        self._total: int | None = None

    def accept(self, page: EvidenceRows) -> bool:
        """Check the next page. True when the table is complete.

        Ends in at most ``max(1, total)`` pages: the total is fixed by the
        first page, and a page that is not final must hold at least one row.
        """
        if page.evidence_id != self._evidence_id:
            raise _malformed("a page names a different evidence_id")
        if page.from_ != self.next_from:
            raise _malformed(f"expected a page from row {self.next_from}, got row {page.from_}")
        if self._total is None:
            self._total = page.total
        elif page.total != self._total:
            raise _malformed(f"the total changed from {self._total} to {page.total}")
        if len(page.rows) > self.page_size:
            raise _malformed(f"{len(page.rows)} rows exceed the page size of {self.page_size}")
        end = self.next_from + len(page.rows)
        if end > self._total:
            raise _malformed(f"rows end at {end}, past the total of {self._total}")
        if page.has_more != (end < self._total):
            raise _malformed(
                f"has_more is {page.has_more} after row {end} of a total of {self._total}"
            )
        if page.has_more and not page.rows:
            raise _malformed(f"an empty page at row {end} of a total of {self._total}")
        self.next_from = end
        return not page.has_more


def _malformed(detail: str) -> UnexpectedError:
    return UnexpectedError(f"malformed evidence page sequence: {detail}")
