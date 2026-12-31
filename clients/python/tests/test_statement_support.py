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
