# SPDX-License-Identifier: Apache-2.0
"""Released facade signatures and forward compatibility of Server responses."""

import ast
from pathlib import Path
from typing import get_args

import pytest
from pydantic import TypeAdapter, ValidationError

import munarium_client
from munarium_client import _grpc_common, models, models_generated
from munarium_client._proto.mmp.v1 import common_pb2, ledger_pb2

CLAIM = {
    "id": "c",
    "version_id": "v",
    "seq": 2**64 - 1,
    "claim_type": "future",
    "subject": "s",
    "key": "k",
    "value": "v",
    "normalized_text": "s.k=v",
    "status": "future",
    "provenance": "future",
    "new_field": [1, 2],
}
FINDING = {"rule_id": "r", "severity": "future", "message": "m", "new_field": True}


def _public_signatures():
    for declaration in ast.parse(Path(models.__file__).read_text("utf-8")).body:
        if isinstance(declaration, ast.ClassDef) and not declaration.name.startswith("_"):
            fields = [ast.unparse(f) for f in declaration.body if isinstance(f, ast.AnnAssign)]
            yield declaration.name + "(" + ", ".join(fields) + ")"
        elif isinstance(declaration, ast.Assign):
            yield ast.unparse(declaration)


def test_released_names_annotations_and_defaults():
    assert "models_generated" not in munarium_client.__all__
    kept = (Path(__file__).parents[1] / "models_kept.txt").read_text("utf-8")
    assert [line for line in kept.splitlines() if line and not line.startswith("#")] == list(
        _public_signatures()
    )


def test_unknown_labels_match_the_grpc_decoder():
    claim = models.Claim.model_validate(CLAIM)
    finding = models.GateFinding.model_validate(FINDING)
    assert claim.model_dump()["new_field"] == [1, 2]
    assert finding.model_dump()["new_field"] is True
    pb_claim = _grpc_common.parse_claim(ledger_pb2.Claim(claim_type=99, status=99, provenance=99))
    pb_finding = _grpc_common.parse_finding(common_pb2.GateFinding(severity=99))
    assert claim.status == pb_claim.status == "disputed"
    assert claim.claim_type == pb_claim.claim_type == "fact"
    assert claim.provenance == pb_claim.provenance == "emergent"
    assert finding.severity == pb_finding.severity == "block"
    assert models.ClaimOutcome(claim=claim, findings=[], head_seq=1).is_disputed
    assert models.EventsOutcome(claims=[claim], findings=[], head_seq=1).is_disputed
    for key in ("status", "claim_type", "provenance"):
        with pytest.raises(ValidationError):
            models.Claim.model_validate({**CLAIM, key: 42})
    with pytest.raises(ValidationError):
        models.GateFinding.model_validate({**FINDING, "severity": 42})


def test_generated_views_preserve_unknown_labels_and_fields():
    for cls, body in [
        (models_generated.ClaimDto, CLAIM),
        (models_generated.GateFindingDto, FINDING),
    ]:
        assert cls.model_validate(body).model_dump(exclude_unset=True) == body


def test_a_reference_names_the_lines_of_its_passage():
    earlier = {
        "id": "s1",
        "collection_id": "c",
        "collection_name": "harbor",
        "index_version": "i",
        "source_id": "src",
        "source_path": "a.pdf",
        "source_content_hash": "00",
        "chunk_id": "k",
    }
    body = {
        **earlier,
        "page": 2,
        "page_basis": "document",
        "region_missing": "other_text_inside",
        "regions": [{"x": 72.0, "y": 90.5, "width": 400.0, "height": 12.0}],
    }
    reference = models_generated.SourceReference.model_validate(body)
    assert reference.page == 2
    assert reference.regions is not None
    assert (reference.regions[0].y, reference.regions[0].width) == (90.5, 400.0)
    assert reference.region is None
    assert reference.region_missing == "other_text_inside"
    assert reference.model_dump(exclude_unset=True) == body
    # A server from before these fields sends none of them.
    older = models_generated.SourceReference.model_validate(earlier)
    assert (older.regions, older.region_missing, older.page_basis) == (None, None, None)


def test_known_labels_round_trip():
    for key, alias in [
        ("claim_type", models.ClaimType),
        ("status", models.ClaimStatus),
        ("provenance", models.Provenance),
    ]:
        for value in get_args(alias):
            assert models.Claim.model_validate({**CLAIM, key: value}).model_dump()[key] == value
    for value in get_args(models.Severity):
        assert models.GateFinding.model_validate({**FINDING, "severity": value}).severity == value


def test_requests_remain_closed():
    request = {"subject": "s", "key": "k", "value": "v"}
    assert models.ClaimInput.model_validate(request).claim_type == "fact"
    for field in ("claim_type", "provenance"):
        with pytest.raises(ValidationError):
            models.ClaimInput.model_validate({**request, field: "future"})
    with pytest.raises(ValidationError):
        TypeAdapter(models.CollectionAvailability).validate_python("future")


@pytest.mark.parametrize("value", [True, 1.0, -1, 2**64])
def test_unsigned_integers_are_exact(value):
    for cls in (models_generated.ClaimDto, models.Claim):
        with pytest.raises(ValidationError) as exc:
            cls.model_validate({**CLAIM, "seq": value})
        assert exc.value.errors()[0]["loc"] == ("seq",)
    for alias in (models_generated.UInt32, models.UInt32):
        with pytest.raises(ValidationError):
            TypeAdapter(alias).validate_python(value)
