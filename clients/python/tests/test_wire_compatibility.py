# SPDX-License-Identifier: Apache-2.0
"""Offline wire regressions; JSON integers never pass through binary64."""

import json

import pytest
from pydantic import ValidationError

from munarium_client import _grpc_common as grpc_wire
from munarium_client import _specs, models
from munarium_client._errors import HeadConflictError, error_from_problem
from munarium_client._proto.mmp.v1 import common_pb2, ledger_pb2
from munarium_client._server_api import ApiRequest, ApiResponse

BOUNDARIES = [0, 2**53 - 1, 2**53, 2**53 + 1, 2**63 - 1, 2**63, 2**64 - 1]
INVALID_UNSIGNED = [-1, 2**64, 1.5, 9007199254740992.0, True, "12", "bad", None]


@pytest.mark.parametrize("dims", [64, 768, 1024, 4096])
def test_semantic_binding_and_index_metadata_round_trip(dims):
    binding = {"expected_revision": 0, "provider_config": "lens", "embedding": {"model": "gte"}}
    assert (
        ApiResponse(200, "application/json", ApiRequest.json(binding).proto().body).json()
        == binding
    )
    metadata = {"index_version": "iv-fixture", "manifest": {"semantic": {"dims": dims}}}
    assert (
        ApiResponse(200, "application/json", ApiRequest.json(metadata).proto().body).json()
        == metadata
    )


@pytest.mark.parametrize("value", BOUNDARIES)
def test_head_and_sequence_models_preserve_exact_json_integers(value):
    raw = json.dumps({"head_seq": value, "as_of_seq": value, "facts": []})
    assert _specs.head("fixture").parse(json.loads(raw)) == value
    page = models.FactsPage.model_validate_json(raw)
    assert page.head_seq == page.as_of_seq == value
    assert json.loads(page.model_dump_json())["head_seq"] == value


@pytest.mark.parametrize("value", INVALID_UNSIGNED)
def test_head_rejects_invalid_integer_tokens(value):
    with pytest.raises((ValueError, TypeError)):
        _specs.head("fixture").parse({"head_seq": value})


@pytest.mark.parametrize("value", INVALID_UNSIGNED)
def test_sequence_models_reject_invalid_integer_tokens(value):
    with pytest.raises(ValidationError):
        models.FactsPage(facts=[], head_seq=value, as_of_seq=0)


@pytest.mark.parametrize("value", BOUNDARIES)
def test_protobuf_sequence_survives_serialization_and_sdk_conversion(value):
    message = ledger_pb2.Claim(seq=value)
    # Unknown varint field 127 is skipped by an older protobuf decoder.
    decoded = ledger_pb2.Claim.FromString(message.SerializeToString() + b"\xf8\x07\x01")
    assert grpc_wire.parse_claim(decoded).seq == value


@pytest.mark.parametrize("value", BOUNDARIES)
def test_full_api_and_conflict_metadata_keep_exact_integers(value):
    payload = {"expected_head": value, "optional": None, "future": {"n": value}}
    request = ApiRequest.json(payload)
    response = ApiResponse(200, "application/json", request.proto().body)
    assert response.json() == payload
    error = error_from_problem(
        409,
        {
            "type": "https://munarium.ioka.io/problems/head-conflict",
            "expected": value,
            "actual": value,
        },
    )
    assert isinstance(error, HeadConflictError)
    assert error.expected == error.actual == value


@pytest.mark.parametrize("usage", [None, {"quality": "future_quality", "input_tokens": None}])
def test_previous_and_additive_current_completion_shapes(usage):
    # Synthetic 1.1 shape and additive current/future shapes, not released binaries.
    previous = {
        "text": "fictional answer",
        "stop_reason": "stop",
        "input_tokens": 2**53 + 1,
        "output_tokens": 1,
        "provider": "fixture",
        "model": "fixture",
    }
    current = {**previous, "usage": usage, "future_optional": {"opaque_id": "id:with/slash+suffix"}}
    for payload in (previous, current):
        typed = models.CompleteResult.model_validate(payload)
        assert typed.input_tokens == 2**53 + 1
        assert typed.invocation_event_id is None
        assert ApiResponse(200, "application/json", ApiRequest.json(payload).body).json() == payload


@pytest.mark.parametrize("value", [0, 999])
def test_unknown_governance_enums_are_conservative(value):
    # 0 is proto3's absent/unset tag; 999 represents a newer server enum.
    claim = grpc_wire.parse_claim(ledger_pb2.Claim(status=value, provenance=value))
    finding = grpc_wire.parse_finding(common_pb2.GateFinding(severity=value))
    assert claim.status == "disputed"
    assert claim.provenance == "emergent"
    assert finding.severity == "block"


def test_known_governance_enums_retain_their_meaning():
    claim = grpc_wire.parse_claim(
        ledger_pb2.Claim(
            status=common_pb2.CLAIM_STATUS_ACCEPTED,
            provenance=ledger_pb2.PROVENANCE_WITNESSED,
        )
    )
    assert claim.status == "accepted"
    assert claim.provenance == "witnessed"
    assert (
        grpc_wire.parse_finding(common_pb2.GateFinding(severity=common_pb2.SEVERITY_INFO)).severity
        == "info"
    )


def test_additive_fields_and_null_omission_keep_existing_typed_behavior():
    page = models.FactsPage.model_validate(
        {"facts": [], "head_seq": 2**53 + 1, "as_of_seq": 0, "future": {"n": 2**63 - 1}}
    )
    assert page.model_dump()["future"] == {"n": 2**63 - 1}
    omitted = models.ClaimInput(subject="fixture", key="key", value="value")
    explicit = models.ClaimInput(subject="fixture", key="key", value="value", origin=None)
    assert _specs.claim_body(omitted) == _specs.claim_body(explicit)
    assert "origin" not in _specs.claim_body(explicit)


def test_evidence_rows_preserve_null_and_empty_string_in_both_directions():
    payload = {
        "evidence_id": "ev-wire-1",
        "from": 0,
        "rows": [
            {"region": "EMEA", "amount": "2770001.00", "note": None},
            {"region": "AMER", "amount": None, "note": ""},
            {"region": "APAC", "amount": "0.00", "note": 'line 1\n"quoted"'},
        ],
        "total": 3,
        "has_more": False,
    }
    raw = json.dumps(payload)
    typed = models.EvidenceRows.model_validate_json(raw)
    spec_parsed = _specs.evidence_rows("ev-wire-1", 0, 10).parse(json.loads(raw))
    assert typed == spec_parsed
    assert typed.rows[0]["note"] is None
    assert typed.rows[1]["note"] == ""
    assert typed.rows[1]["amount"] is None
    assert typed.rows[2]["note"] == 'line 1\n"quoted"'

    dumped = json.loads(typed.model_dump_json(by_alias=True))
    assert dumped == payload
    bridge = ApiResponse(200, "application/json", ApiRequest.json(dumped).proto().body).json()
    assert bridge == payload

    one_col = {
        "evidence_id": "ev-wire-one-col",
        "from": 0,
        "rows": [{"text": None}, {"text": ""}],
        "total": 2,
        "has_more": False,
    }
    parsed_one_col = models.EvidenceRows.model_validate(one_col)
    assert parsed_one_col.rows[0]["text"] is None
    assert parsed_one_col.rows[1]["text"] == ""
    assert json.loads(parsed_one_col.model_dump_json(by_alias=True)) == one_col


def test_exact_token_totals() -> None:
    cost = models.CostRow(
        provider="p",
        model="m",
        turns=2,
        overridden_turns=0,
        input_tokens=2**63 - 1,
        input_tokens_exact=str(2**63),
        output_tokens=1,
    )
    assert cost.input_tokens_exact == "9223372036854775808"
    assert cost.output_tokens_exact is None
    usage = models.UsageRow(
        key="k",
        interactions=1,
        turns=3,
        completion_input_tokens=1,
        completion_output_tokens=2**63 - 1,
        completion_output_tokens_exact=str(2**64),
    )
    assert usage.completion_output_tokens_exact == "18446744073709551616"
    assert usage.completion_input_tokens_exact is None
