# SPDX-License-Identifier: Apache-2.0
"""The installed grpcio requirement must match what the shipped stubs accept."""

import importlib
import importlib.util
from importlib.metadata import requires, version
from pathlib import Path

import grpc
import pytest
from packaging.requirements import Requirement  # installed with pytest
from packaging.version import Version

import munarium_client._proto.mmp.v1 as stub_package

STUBS = sorted(Path(stub_package.__path__[0]).glob("*_pb2_grpc.py"))
MODULES = [importlib.import_module(f"{stub_package.__name__}.{path.stem}") for path in STUBS]
REQUIRED = max((module.GRPC_GENERATED_VERSION for module in MODULES), key=Version)


def _release_below(release: str) -> str:
    major, minor, patch = (int(part) for part in release.split("."))
    if patch:
        return f"{major}.{minor}.{patch - 1}"
    return f"{major}.{minor - 1}.999" if minor else f"{major - 1}.999.999"


def _stub_accepts(path: Path) -> bool:
    """Run one shipped stub, with its own version guard, outside sys.modules."""
    spec = importlib.util.spec_from_file_location("_grpc_floor_check", path)
    assert spec is not None and spec.loader is not None
    try:
        spec.loader.exec_module(importlib.util.module_from_spec(spec))
    except RuntimeError as error:
        assert "The grpc package installed is at version" in str(error)
        return False
    return True


def _runtime_requirement() -> Requirement:
    declared = [Requirement(line) for line in requires("munarium-client") or []]
    (requirement,) = [r for r in declared if r.name == "grpcio" and r.marker is None]
    return requirement


@pytest.mark.parametrize(
    ("release", "supported"), [(_release_below(REQUIRED), False), (REQUIRED, True)]
)
def test_metadata_admits_only_releases_the_stubs_accept(
    release: str, supported: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(grpc, "__version__", release)
    assert [_stub_accepts(path) for path in STUBS] == [supported] * len(STUBS)
    assert _runtime_requirement().specifier.contains(release) is supported


def test_installed_grpcio_is_admitted_and_imports() -> None:
    assert _runtime_requirement().specifier.contains(version("grpcio"))
    assert importlib.import_module("munarium_client.grpc_transport")
