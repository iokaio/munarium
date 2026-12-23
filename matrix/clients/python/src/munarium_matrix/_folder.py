# SPDX-License-Identifier: Apache-2.0
"""Typed authoring for the Matrix folder document-source asset."""

from __future__ import annotations

import hashlib
import json
import unicodedata
from dataclasses import dataclass
from typing import Any

FOLDER_MEDIA_TYPES = (
    "text/plain",
    "text/markdown",
    "text/html",
    "text/csv",
    "application/json",
    "application/x-ndjson",
    "application/yaml",
    "application/xml",
    "application/pdf",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
)
"""Formats the folder connector admits; Server must support their extraction."""


def folder_scope_id(name: str, path: str, source_class: str) -> str:
    """Derive the same scope ID as the service without disclosing the host path."""
    if (
        not path
        or any(c in path for c in ("\\", "\x00", ":"))
        or any(part in ("", ".", "..") for part in path.split("/"))
        or not name
        or not source_class
        or any(unicodedata.category(c) == "Cc" for c in name + source_class)
    ):
        raise ValueError("a folder source requires a relative path, name and class")
    digest = hashlib.sha256(b"matrix-document-folder-scope@1\0")
    for value in (name, path, source_class):
        encoded = value.encode("utf-8")
        digest.update(len(encoded).to_bytes(8, "big"))
        digest.update(encoded)
    return "folder:" + digest.hexdigest()


@dataclass(frozen=True)
class FolderTarget:
    """An ingest principal and path bound to a Server-configured class.

    Configure the class's access level, compartments and tenant in Server;
    Matrix cannot derive filesystem ACLs or set Server collection policy.
    """

    label: str
    path_prefix: str
    principal: str
    credential_ref: str


@dataclass(frozen=True)
class FolderSource:
    """Build JSON accepted by Matrix's YAML asset endpoint for create or update."""

    name: str
    version: int
    path: str
    source_class: str
    target: FolderTarget
    max_bytes: int = 8 * 1024 * 1024
    include: tuple[str, ...] = ()
    exclude: tuple[str, ...] = ()
    media_types: tuple[str, ...] = FOLDER_MEDIA_TYPES

    def as_dict(self) -> dict[str, Any]:
        if (
            type(self.version) is not int
            or not 1 <= self.version <= 2**32 - 1
            or type(self.max_bytes) is not int
            or not 1 <= self.max_bytes <= 64 * 1024 * 1024
        ):
            raise ValueError(
                "version must be 1 to 4294967295 and max_bytes must be 1 to 67108864"
            )
        scope = folder_scope_id(self.name, self.path, self.source_class)
        return {
            "apiVersion": "munarium.ioka.io/v1",
            "kind": "DocumentSource",
            "metadata": {"name": self.name, "version": self.version},
            "spec": {
                "connector": "folder",
                "connection": {"settings": {"path": self.path}},
                "egress": {"allowHosts": []},
                "scope": {
                    "id": scope,
                    "include": list(self.include),
                    "exclude": list(self.exclude),
                    "mediaTypes": list(self.media_types),
                },
                "maxBytes": self.max_bytes,
                "serverTargets": {
                    self.source_class: {
                        "label": self.target.label,
                        "pathPrefix": self.target.path_prefix,
                        "principal": self.target.principal,
                        "credentialRef": self.target.credential_ref,
                    }
                },
                "sourceClass": self.source_class,
                "unmapped": "skip",
            },
        }

    def to_json(self) -> str:
        """Return JSON, which Matrix accepts through its YAML asset endpoint."""
        return json.dumps(self.as_dict(), ensure_ascii=False)
