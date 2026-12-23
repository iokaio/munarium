# SPDX-License-Identifier: Apache-2.0
"""Apply the fictional DynamoDB source and contract, then verify its question.

Run from the repository root after starting Matrix and the fixture described in
fixtures/dynamodb-query-document/README.md. Set MUNARIUM_MATRIX_URL and
MUNARIUM_MATRIX_TOKEN for a Matrix control endpoint.
"""

from __future__ import annotations

import os
from pathlib import Path

from munarium_matrix import MatrixClient


def apply_and_verify(client: MatrixClient, root: Path) -> int:
    """Submit the reviewed YAML without changing its dialect or statement."""
    source = root / "fixtures/dynamodb-query-document/source.yaml"
    contract = root / "fixtures/assets/valid/contract.dynamodb-customer-balance.yaml"
    client.apply(source.read_bytes().decode("utf-8"))
    client.apply(contract.read_bytes().decode("utf-8"))
    result = client.verify("customer-balances")
    for question in result.questions:
        print(f"{question.question}: {'passed' if question.ok else 'failed'}")
    return (
        3
        if result.failed or any(not question.ok for question in result.questions)
        else 0
    )


def main() -> int:
    url = os.environ["MUNARIUM_MATRIX_URL"]
    token = os.environ["MUNARIUM_MATRIX_TOKEN"]
    with MatrixClient(url, token=token) as client:
        return apply_and_verify(client, Path.cwd())


if __name__ == "__main__":
    raise SystemExit(main())
