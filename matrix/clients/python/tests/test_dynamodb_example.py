# SPDX-License-Identifier: Apache-2.0
"""Check the example sends the actual reviewed fixture and handles verification."""

import runpy
from pathlib import Path

import httpx
import pytest

from munarium_matrix import MatrixClient


@pytest.mark.parametrize(
    ("failed", "question_ok", "expected"),
    [(0, True, 0), (1, False, 3), (0, False, 3)],
)
def test_contract_example_submits_fixture_unchanged_and_checks_verification(
    failed: int, question_ok: bool, expected: int
):
    root = Path(__file__).resolve().parents[3]
    example = runpy.run_path(str(root / "clients/python/examples/dynamodb_contract.py"))
    source = (root / "fixtures/dynamodb-query-document/source.yaml").read_bytes()
    contract = (
        root / "fixtures/assets/valid/contract.dynamodb-customer-balance.yaml"
    ).read_bytes()
    seen: list[bytes] = []

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == "/v1/assets":
            assert request.headers["content-type"] == "text/yaml"
            seen.append(request.content)
            return httpx.Response(
                200,
                json={
                    "asset_ref": "fixture@1",
                    "kind": "QueryContract",
                    "unchanged": False,
                },
            )
        assert request.url.path == "/v1/contracts/customer-balances/verify"
        return httpx.Response(
            200,
            json={
                "contract": "customer-balances@1",
                "passed": int(question_ok),
                "failed": failed,
                "questions": [
                    {"question": "balance", "ok": question_ok, "failures": []}
                ],
            },
        )

    with MatrixClient("http://matrix.test", token="fixture") as client:
        client._http.close()
        client._http = httpx.Client(
            transport=httpx.MockTransport(handler), headers=client._headers
        )
        assert example["apply_and_verify"](client, root) == expected
    assert seen == [source, contract]
