# SPDX-License-Identifier: Apache-2.0
from datetime import date
from unittest.mock import Mock

import pytest
from munarium_matrix import MatrixError, QueryDocumentSlice  # type: ignore[import-untyped]

from time_slice_demo.matrix import capture_slice

SEPTEMBER = date(2026, 9, 30)
PATH = "workshop/slices/production-slices/2026-09-30.md"


def test_sync_refusal_cannot_replace_the_original_capture() -> None:
    matrix = Mock()
    original = QueryDocumentSlice(
        slice=SEPTEMBER, published=True, path=PATH, job_id="original", state="done"
    )
    replacement = QueryDocumentSlice(
        slice=SEPTEMBER, published=True, path=PATH, job_id="replacement", state="done"
    )
    matrix.query_document_slices.side_effect = [[original], [replacement]]
    matrix.run_query_document.side_effect = MatrixError(
        "refused", code="query_document_slice_changed"
    )

    with pytest.raises(RuntimeError, match="changed slice status"):
        capture_slice(
            matrix, "production-slices", SEPTEMBER, "query_document_slice_changed", PATH
        )
    matrix.run_query_document.assert_called_once_with("production-slices", SEPTEMBER)


def test_sync_refusal_confirms_that_no_publication_appeared() -> None:
    matrix = Mock()
    published = QueryDocumentSlice(
        slice=SEPTEMBER, published=True, path=PATH, job_id="unexpected", state="done"
    )
    matrix.query_document_slices.side_effect = [[], [published]]
    matrix.run_query_document.side_effect = MatrixError(
        "refused", code="query_document_history_required"
    )

    with pytest.raises(RuntimeError, match="changed slice status"):
        capture_slice(
            matrix, "no-history", SEPTEMBER, "query_document_history_required"
        )
