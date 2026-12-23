# SPDX-License-Identifier: Apache-2.0
"""Typed query-document declarations and slice status."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import date
from typing import Any


@dataclass(frozen=True)
class SliceBinding:
    """Bind a contract date parameter to the requested slice."""


@dataclass(frozen=True)
class LiteralBinding:
    type: str
    value: Any
    scale: int | None = None
    element_type: str | None = None

    def as_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {"type": self.type, "value": self.value}
        if self.scale is not None:
            result["scale"] = self.scale
        if self.element_type is not None:
            result["elementType"] = self.element_type
        return result


@dataclass(frozen=True)
class QueryDocumentSection:
    name: str
    contract: str
    source_class: str
    parameters: dict[str, SliceBinding | LiteralBinding]

    def as_dict(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "contract": self.contract,
            "sourceClass": self.source_class,
            "parameters": {
                name: {"slice": True}
                if isinstance(value, SliceBinding)
                else value.as_dict()
                for name, value in self.parameters.items()
            },
        }


@dataclass(frozen=True)
class QueryDocument:
    name: str
    version: int
    output_prefix: str
    access_level: int
    compartments: list[str]
    dates: list[date]
    sections: list[QueryDocumentSection]

    def as_dict(self) -> dict[str, Any]:
        return {
            "apiVersion": "munarium.ioka.io/v1",
            "kind": "QueryDocument",
            "metadata": {"name": self.name, "version": self.version},
            "spec": {
                "outputPrefix": self.output_prefix,
                "authorizationClass": {
                    "accessLevel": self.access_level,
                    "compartments": self.compartments,
                },
                "slices": {"dates": [value.isoformat() for value in self.dates]},
                "sections": [value.as_dict() for value in self.sections],
            },
        }


@dataclass(frozen=True)
class QueryDocumentRefusal:
    code: str
    refusal_class: str
    message: str


@dataclass(frozen=True)
class QueryDocumentSlice:
    slice: date
    state: str
    published: bool
    job_id: str | None = None
    path: str | None = None
    refusal: QueryDocumentRefusal | None = None


def decode_slices(raw: dict[str, Any]) -> list[QueryDocumentSlice]:
    result = []
    for item in raw["slices"]:
        refusal = item.get("refusal")
        result.append(
            QueryDocumentSlice(
                slice=date.fromisoformat(item["slice"]),
                state=item["state"],
                published=item["published"],
                job_id=item.get("job_id"),
                path=item.get("path"),
                refusal=QueryDocumentRefusal(
                    code=refusal["code"],
                    refusal_class=refusal["class"],
                    message=refusal["message"],
                )
                if refusal is not None
                else None,
            )
        )
    return result
