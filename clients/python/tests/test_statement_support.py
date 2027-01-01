# SPDX-License-Identifier: Apache-2.0
from munarium_client import _grpc_common, models
from munarium_client._proto.mmp.v1 import session_pb2


def test_statement_support_wire() -> None:
    base = dict(
        provider="p", model="m", was_override=False, text="Ok.", input_tokens=1, output_tokens=1
    )
    assert getattr(models.TurnCompletion.model_validate(base), "statement_support", None) is None
    receipt = {
        "mode": "disclose",
        "refused": False,
        "supported": 1,
        "weak": 0,
        "unsupported": 0,
        "not_checked": 0,
        "not_statement": 0,
        "results": [
            {
                "start": 0,
                "end": 3,
                "result": "supported",
                "passages": 1,
                "model_revision": "m1",
                "limits": {"weak": 0.2, "supported": 0.8},
            }
        ],
    }
    value = models.TurnCompletion.model_validate({**base, "statement_support": receipt})
    assert value.model_dump(exclude_none=True)["statement_support"] == receipt
    turn = session_pb2.TurnResponse()
    turn.completion.text = "Ok."
    assert _grpc_common.parse_turn_response(turn).completion is not None
    turn.completion.statement_support.CopyFrom(session_pb2.StatementSupport(**receipt))  # type: ignore[arg-type]
    decoded = _grpc_common.parse_turn_response(turn).completion
    assert decoded is not None
    assert decoded.statement_support == value.statement_support


def test_certified_completion() -> None:
    assert session_pb2.TurnCompletion.DESCRIPTOR.fields_by_name["certification"].number == 11
    turn = session_pb2.TurnResponse()
    turn.completion.text = "Approved."
    old = _grpc_common.parse_turn_response(turn).completion
    assert old is not None and old.certification is None
    mark = models.Certification(id=42, reviewed_at="2027-01-05T14:02:00Z")
    turn.completion.certification.CopyFrom(session_pb2.Certification(**mark.model_dump()))
    result = _grpc_common.parse_turn_response(turn).completion
    assert result is not None and result.certification == mark


def test_model_context_wire() -> None:
    fields = session_pb2.TurnCompletion.DESCRIPTOR.fields_by_name
    assert fields["multi_collection"].number == 9
    assert fields["model_context"].number == 10
    turn = session_pb2.TurnResponse()
    turn.completion.text = "Ok."
    old = _grpc_common.parse_turn_response(turn).completion
    assert old is not None and old.model_context is None
    receipt = models.ModelContext(
        window="known",
        window_tokens=8192,
        estimate="utf8_bytes_plus_32",
        passages_sent=2,
        passages_omitted=1,
        reserved_output_tokens=1024,
    )
    turn.shortened_stages.append("lexical")
    assert _grpc_common.parse_turn_response(turn).shortened_stages == ["lexical"]
    turn.completion.model_context.CopyFrom(session_pb2.ModelContext(**receipt.model_dump()))
    turn.completion.multi_collection.compared.append("orchids")
    decoded = session_pb2.TurnResponse.FromString(turn.SerializeToString())
    result = _grpc_common.parse_turn_response(decoded).completion
    assert result is not None and result.model_context == receipt
    assert result.multi_collection is not None and result.multi_collection.compared == ["orchids"]
