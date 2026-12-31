# SPDX-License-Identifier: Apache-2.0
"""The generated access-token messages carry ``mcp_sets`` as admin.proto declares it.

The field numbers and bytes are literals, so stale stubs or a renumbered field fail here.
"""

from __future__ import annotations

from typing import Any

import pytest
from google.protobuf.descriptor import FieldDescriptor

from munarium_client._proto.mmp.v1 import admin_pb2

# Message, field number, that number's length-delimited tag, and an encoded uid "reader".
MESSAGES = [
    pytest.param(
        admin_pb2.IssueAccessTokenRequest, 7, b"\x3a", b"\x0a\x06reader", id="issue-request"
    ),
    pytest.param(admin_pb2.AccessTokenInfo, 11, b"\x5a", b"\x12\x06reader", id="token-info"),
]


@pytest.mark.parametrize(("message", "number", "tag", "uid"), MESSAGES)
def test_mcp_sets_is_a_repeated_string_at_its_declared_number(
    message: Any, number: int, tag: bytes, uid: bytes
) -> None:
    field = message.DESCRIPTOR.fields_by_name.get("mcp_sets")
    assert field is not None, "stale stubs: run python scripts/gen_protos.py"
    assert field.number == number
    assert field.type == FieldDescriptor.TYPE_STRING
    assert field.is_repeated


@pytest.mark.parametrize(("message", "number", "tag", "uid"), MESSAGES)
def test_mcp_sets_round_trips_in_order(message: Any, number: int, tag: bytes, uid: bytes) -> None:
    names = ["support-desk", "research"]
    encoded = uid + tag + b"\x0csupport-desk" + tag + b"\x08research"
    assert message(uid="reader", mcp_sets=names).SerializeToString() == encoded
    assert list(message.FromString(encoded).mcp_sets) == names


@pytest.mark.parametrize(("message", "number", "tag", "uid"), MESSAGES)
def test_absent_mcp_sets_reads_as_empty_and_writes_nothing(
    message: Any, number: int, tag: bytes, uid: bytes
) -> None:
    assert list(message.FromString(uid).mcp_sets) == []
    assert message(uid="reader", mcp_sets=[]).SerializeToString() == uid
