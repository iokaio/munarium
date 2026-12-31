# SPDX-License-Identifier: Apache-2.0
import pytest

from munarium_client import UnexpectedError, _grpc_common, models
from munarium_client._proto.mmp.v1 import session_pb2


def test_multi_collection_turn() -> None:
    wire = session_pb2.TurnResponse()
    wire.completion.text = "A."
    legacy = _grpc_common.parse_turn_response(wire).completion
    assert legacy is not None
    assert getattr(legacy, "multi_collection", None) is None
    hit = {"collection": "a", "chunk_id": "doc", "index_version": "v1"}
    report = {
        "compared": ["a", "b"],
        "not_searched": ["c"],
        "partial": True,
        "exhaustive": False,
        "unverified": 1,
        "statements": [{"start": 0, "end": 2, "uncited": False, "citations": [hit]}],
        "conflicts": [
            {"left": {**hit, "quote": "A"}, "right": {**hit, "collection": "b", "quote": "B"}}
        ],
    }
    wire.completion.multi_collection.CopyFrom(session_pb2.MultiCollection(**report))  # type: ignore[arg-type]
    response = _grpc_common.parse_turn_response(wire).completion
    assert response is not None
    assert response.model_dump(exclude_none=True).get("multi_collection") == report
    rest = models.TurnCompletion.model_validate({**legacy.model_dump(), "multi_collection": report})
    assert rest.multi_collection == response.multi_collection


def test_conflict_requires_both_sides() -> None:
    wire = session_pb2.TurnResponse()
    wire.completion.multi_collection.conflicts.add().left.quote = "A"
    with pytest.raises(UnexpectedError, match="Missing collection conflict side"):
        _grpc_common.parse_turn_response(wire)
