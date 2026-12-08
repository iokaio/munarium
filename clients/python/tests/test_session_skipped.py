# SPDX-License-Identifier: Apache-2.0
"""Offline tests for a session turn's skipped collections (Server 1.6.0).

REST returns ``skipped`` as an array of ``{collection, reason}``, or omits it
for a turn recorded before Server 1.6.0. The typed gRPC ``SessionTurn``
carries the same array as ``skipped_json``: ``"[]"`` means none skipped and
an empty string means not recorded.
"""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src"))

from munarium_client import models as m  # noqa: E402
from munarium_client._grpc_common import parse_session  # noqa: E402
from munarium_client._proto.mmp.v1 import session_pb2  # noqa: E402


def _session(*skipped_json: str) -> session_pb2.GetSessionResponse:
    return session_pb2.GetSessionResponse(
        session_id="s-1",
        turns=[
            session_pb2.SessionTurn(ordinal=i + 1, query="q", skipped_json=s)
            for i, s in enumerate(skipped_json)
        ],
    )


def test_grpc_skipped_json_maps_to_the_rest_shape() -> None:
    session = parse_session(
        _session(
            '[{"collection":"pending","reason":"no_active_index"}]',
            "[]",
            "",
            "not json",
        )
    )
    listed, none, unrecorded, mangled = (t.skipped for t in session.turns)
    assert listed == [m.SkippedCollection(collection="pending", reason="no_active_index")]
    assert none == []
    assert unrecorded is None
    assert mangled is None


def test_rest_turn_with_and_without_skipped_decodes() -> None:
    base = {"ordinal": 1, "query": "q", "collections_searched": [], "created_at": "t"}
    new = m.SessionTurn.model_validate(
        {**base, "skipped": [{"collection": "pending", "reason": "no_active_index"}]}
    )
    assert new.skipped is not None and new.skipped[0].reason == "no_active_index"
    assert m.SessionTurn.model_validate(base).skipped is None
