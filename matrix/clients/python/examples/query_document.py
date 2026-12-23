# SPDX-License-Identifier: Apache-2.0
"""Apply a declaration and queue a slice against an operator's Matrix."""

import os
from datetime import date

from munarium_matrix import (
    LiteralBinding,
    MatrixClient,
    QueryDocument,
    QueryDocumentSection,
    SliceBinding,
)


def declaration() -> QueryDocument:
    return QueryDocument(
        name="fictional-pipeline-python",
        version=1,
        output_prefix="reports/fictional-pipeline",
        access_level=0,
        compartments=[],
        dates=[date(2026, 9, 30), date(2026, 10, 31)],
        sections=[
            QueryDocumentSection(
                name="joined",
                contract="query-document-joined@1",
                source_class="readers",
                parameters={
                    "account_id": LiteralBinding("int64", "1"),
                    "as_of": SliceBinding(),
                },
            ),
            QueryDocumentSection(
                name="events",
                contract="query-document-events@1",
                source_class="readers",
                parameters={
                    "account_id": LiteralBinding("int64", "1"),
                    "as_of": SliceBinding(),
                },
            ),
        ],
    )


def main() -> None:
    with MatrixClient(
        os.environ["MUNARIUM_MATRIX_URL"],
        token=os.environ["MUNARIUM_MATRIX_TOKEN"],
        ca_bundle_file=os.environ.get("MUNARIUM_MATRIX_CA_BUNDLE_FILE"),
    ) as client:
        client.apply_query_document(declaration())
        print(
            client.run_query_document(
                "fictional-pipeline-python", date(2026, 9, 30)
            ).jobs
        )
        for status in client.query_document_slices("fictional-pipeline-python"):
            print(status.slice, status.state, status.path)


if __name__ == "__main__":
    main()
