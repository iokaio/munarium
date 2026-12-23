# SPDX-License-Identifier: Apache-2.0
"""Authoring a folder source uses the service's scoped asset grammar."""

import json

import httpx
import pytest

from munarium_matrix import FolderSource, FolderTarget, MatrixClient, folder_scope_id


def test_folder_source_can_be_applied_and_updated() -> None:
    assert folder_scope_id("docs", "files", "readers") == (
        "folder:5a2ec5ed1bffc0b3297c0966c7583a85c403ea14472797273f176e044014ded5"
    )
    target = FolderTarget("fictional", "uploads/readers", "loader", "env:INGEST")
    asset = FolderSource(
        "docs",
        2,
        "files",
        "readers",
        target,
        max_bytes=4096,
        include=("**/*.txt",),
        exclude=("private/**",),
    )
    seen = []

    def handler(request: httpx.Request) -> httpx.Response:
        assert request.method == "POST"
        assert request.url.path == "/v1/assets"
        seen.append(json.loads(request.content))
        return httpx.Response(
            200,
            json={"asset_ref": "docs@2", "kind": "DocumentSource", "unchanged": False},
        )

    with MatrixClient("http://matrix.test") as client:
        client._http.close()
        client._http = httpx.Client(transport=httpx.MockTransport(handler))
        assert client.apply(asset.to_json()).asset_ref == "docs@2"
    spec = seen[0]["spec"]
    assert spec["connector"] == "folder"
    assert spec["connection"]["settings"]["path"] == "files"
    assert spec["scope"]["include"] == ["**/*.txt"]
    assert spec["scope"]["exclude"] == ["private/**"]
    assert spec["maxBytes"] == 4096
    assert spec["serverTargets"]["readers"]["credentialRef"] == "env:INGEST"


@pytest.mark.parametrize(
    "path", ["", "../outside", "/absolute", "C:/outside", "a/../b", "a\\b"]
)
def test_folder_scope_rejects_unconfined_paths(path: str) -> None:
    with pytest.raises(ValueError):
        folder_scope_id("docs", path, "readers")


@pytest.mark.parametrize("max_bytes", [0, 64 * 1024 * 1024 + 1])
def test_folder_source_rejects_invalid_size(max_bytes: int) -> None:
    target = FolderTarget("fictional", "uploads/readers", "loader", "env:INGEST")
    with pytest.raises(ValueError):
        FolderSource(
            "docs", 1, "files", "readers", target, max_bytes=max_bytes
        ).as_dict()


def test_folder_source_rejects_non_integer_and_out_of_range_values() -> None:
    target = FolderTarget("fictional", "uploads/readers", "loader", "env:INGEST")
    for version in (0, 2**32):
        with pytest.raises(ValueError):
            FolderSource("docs", version, "files", "readers", target).as_dict()
    with pytest.raises(ValueError):
        FolderSource("docs", 1, "files", "readers", target, max_bytes=True).as_dict()
