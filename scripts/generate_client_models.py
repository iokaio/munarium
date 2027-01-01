# SPDX-License-Identifier: Apache-2.0
"""Emit transport-independent client models from Server's OpenAPI 3.1 schemas.

Run through server/tools/gate_catalog.py regenerate. Only the Python standard
library is needed. Keep these passive wire views separate from request
validation and from the public types of each released client.
"""

import json
import keyword
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OPENAPI = "server/docs/api/openapi.json"
PYTHON = "clients/python/src/munarium_client/models_generated.py"


@dataclass(frozen=True)
class Type:
    kind: str
    name: str = ""
    item: "Type | None" = None
    optional: bool = False


def reference(schema):
    prefix = "#/components/schemas/"
    ref = schema["$ref"]
    if not ref.startswith(prefix):
        raise ValueError(f"unsupported reference {ref}")
    return ref[len(prefix) :]


def read_models(schemas):
    """Resolve object composition. Keep only shared required fields of variants.

    Untagged unions and open discriminators can acquire new variants. Use a
    single view of their fields, refusing incompatible types at generation time.
    """
    objects = {}
    aliases = {}

    def field(schema, name, optional=False):
        if "oneOf" in schema:
            parts = [s for s in schema["oneOf"] if s.get("type") != "null"]
            if len(parts) != 1:
                raise ValueError(f"unsupported union in {name}")
            return field(parts[0], name, optional or len(schema["oneOf"]) > 1)
        if "$ref" in schema:
            target = reference(schema)
            if target not in schemas:
                raise ValueError(f"unknown schema {target}")
            return Type("ref", name=target, optional=optional)
        kind = schema.get("type")
        if isinstance(kind, list):
            (kind,) = [t for t in kind if t != "null"]
            optional = True
        if kind == "object" and "properties" in schema:
            if name in schemas or name in objects:
                raise ValueError(f"duplicate nested model {name}")
            objects[name] = fields(schema, name)
            return Type("ref", name=name, optional=optional)
        if kind == "array":
            return Type(
                "array", item=field(schema["items"], name + "Item"), optional=optional
            )
        if kind == "object":
            values = schema.get("additionalProperties")
            if isinstance(values, dict):
                return Type(
                    "map", item=field(values, name + "Value"), optional=optional
                )
            # Server uses open objects for arbitrary JSON, including arrays.
            kind = "json"
        if kind == "integer":
            bits = {None: "64", "int32": "32", "int64": "64"}[schema.get("format")]
            kind = ("u" if schema.get("minimum", -1) >= 0 else "i") + bits
        if kind is None and not schema.keys() - {"description", "default"}:
            kind = "json"
        if kind not in {
            "string",
            "boolean",
            "number",
            "json",
            "u32",
            "u64",
            "i32",
            "i64",
        }:
            raise ValueError(f"unsupported type in {name}: {schema}")
        return Type(kind, optional=optional)

    def fields(schema, name):
        if "$ref" in schema:
            return fields(schemas[reference(schema)], name)
        if "properties" in schema:
            return {
                key: field(
                    prop,
                    name + key.title().replace("_", ""),
                    key not in schema.get("required", []),
                )
                for key, prop in sorted(schema["properties"].items())
            }
        union = "oneOf" in schema
        parts = [fields(s, name) for s in schema["oneOf" if union else "allOf"]]
        merged = {}
        for key in sorted(set().union(*parts)):
            values = [part[key] for part in parts if key in part]
            types = {(v.kind, v.name, v.item) for v in values}
            if len(types) != 1:
                raise ValueError(f"incompatible variants in {name}.{key}: {types}")
            absent = len(values) != len(parts)
            optional = (
                (absent or any(v.optional for v in values))
                if union
                else all(v.optional for v in values)
            )
            merged[key] = Type(*types.pop(), optional)
        return merged

    for name, schema in sorted(schemas.items()):
        if {"properties", "oneOf", "allOf"} & schema.keys():
            objects[name] = fields(schema, name)
        else:
            aliases[name] = field(schema, name)
    return dict(sorted(objects.items())), aliases


def python_type(t):
    if t.kind == "array":
        value = f"list[{python_type(t.item)}]"
    elif t.kind == "map":
        value = f"dict[str, {python_type(t.item)}]"
    elif t.kind == "ref":
        value = t.name
    else:
        value = {
            "string": "str",
            "boolean": "bool",
            "number": "float",
            "json": "Any",
            "u32": "UInt32",
            "u64": "UInt64",
            "i32": "int",
            "i64": "int",
        }[t.kind]
    return value + (" | None" if t.optional else "")


def python_models(objects, aliases):
    lines = [
        '''# SPDX-License-Identifier: Apache-2.0
"""Generated from OpenAPI by scripts/generate_client_models.py."""

from __future__ import annotations

from typing import Annotated, Any

from pydantic import BaseModel, ConfigDict, Field

UInt64 = Annotated[int, Field(strict=True, ge=0, le=2**64 - 1)]
UInt32 = Annotated[int, Field(strict=True, ge=0, le=2**32 - 1)]
'''
    ]
    for name, alias in aliases.items():
        lines.append(f"{name} = {python_type(alias)}")
    lines.extend(
        [
            "",
            "",
            "class _Model(BaseModel):",
            '    model_config = ConfigDict(extra="allow")',
        ]
    )
    for name, members in objects.items():
        lines.extend(["", "", f"class {name}(_Model):"])
        for key, t in members.items():
            default = " = None" if t.optional else ""
            identifier = key
            if keyword.iskeyword(key):
                identifier += "_"
                default = f' = Field({"None, " if t.optional else ""}alias="{key}")'
            lines.append(f"    {identifier}: {python_type(t)}{default}")
        if not members:
            lines.append("    pass")
    lines.extend(
        ["", "", "for _model in _Model.__subclasses__():", "    _model.model_rebuild()"]
    )
    return "\n".join(lines) + "\n"


RUST = "clients/rust/munarium-client/src/models_generated.rs"


def rust_type(t):
    if t.kind == "array":
        value = f"Vec<{rust_type(t.item)}>"
    elif t.kind == "map":
        value = f"BTreeMap<String, {rust_type(t.item)}>"
    elif t.kind == "ref":
        value = t.name.replace("_", "")
    else:
        value = {
            "string": "String",
            "boolean": "bool",
            "number": "f64",
            "json": "serde_json::Value",
            "u32": "u32",
            "u64": "u64",
            "i32": "i32",
            "i64": "i64",
        }[t.kind]
    return f"Option<{value}>" if t.optional else value


def rust_models(objects, aliases):
    lines = [
        "// SPDX-License-Identifier: Apache-2.0",
        "//! Generated from OpenAPI by scripts/generate_client_models.py.",
        "use serde::{Deserialize, Serialize};",
        "use std::collections::BTreeMap;",
        "",
    ]
    for name, t in aliases.items():
        lines.append(f"pub type {name} = {rust_type(t)};")
    for name, members in objects.items():
        lines.extend(
            [
                "",
                "#[derive(Debug, Clone, Serialize, Deserialize)]",
                f"pub struct {name.replace('_', '')} {{",
            ]
        )
        for key, t in members.items():
            identifier = key
            if key in {"type", "ref"}:
                identifier = "r#" + key
            elif key == "apiVersion":
                identifier = "api_version"
                lines.append('    #[serde(rename = "apiVersion")]')
            if t.optional:
                lines.append('    #[serde(skip_serializing_if = "Option::is_none")]')
            lines.append(f"    pub {identifier}: {rust_type(t)},")
        lines.extend(
            [
                "    #[serde(flatten)]",
                "    pub additional_fields: BTreeMap<String, serde_json::Value>,",
                "}",
            ]
        )
    return "\n".join(lines) + "\n"


DOTNET = "clients/dotnet/src/Ioka.Munarium.Client/Models.Generated.cs"


def member_name(key):
    return "".join(s[:1].upper() + s[1:] for s in key.split("_"))


def dotnet_type(t, aliases):
    if t.kind == "array":
        value = f"List<{dotnet_type(t.item, aliases)}>"
    elif t.kind == "map":
        value = f"Dictionary<string, {dotnet_type(t.item, aliases)}>"
    elif t.kind == "ref":
        value = (
            dotnet_type(aliases[t.name], aliases)
            if t.name in aliases
            else t.name.replace("_", "")
        )
    else:
        value = {
            "string": "string",
            "boolean": "bool",
            "number": "double",
            "json": "JsonElement",
            "u32": "uint",
            "u64": "ulong",
            "i32": "int",
            "i64": "long",
        }[t.kind]
    return value + ("?" if t.optional else "")


def dotnet_models(objects, aliases):
    lines = [
        "// SPDX-License-Identifier: Apache-2.0",
        "// Generated from OpenAPI by scripts/generate_client_models.py.",
        "#nullable enable",
        "using System.Text.Json;",
        "using System.Text.Json.Serialization;",
        "",
        "namespace Ioka.Munarium.Client.Generated;",
    ]
    for name, members in objects.items():
        model = name.replace("_", "")
        lines.extend(["", f"public sealed record {model}", "{"])
        for key, t in members.items():
            identifier = member_name(key)
            if identifier == model:
                identifier += "Value"
            required = "" if t.optional else "required "
            lines.append(
                f'    [JsonPropertyName("{key}")] public {required}{dotnet_type(t, aliases)} {identifier} {{ get; init; }}'
            )
        lines.extend(
            [
                "    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }",
                "}",
            ]
        )
    lines.extend(
        [
            "",
            "[JsonSourceGenerationOptions(DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull, GenerationMode = JsonSourceGenerationMode.Metadata)]",
        ]
    )
    for name in objects:
        lines.append(f"[JsonSerializable(typeof({name.replace('_', '')}))]")
    lines.append("public partial class OpenApiJsonContext : JsonSerializerContext { }")
    return "\n".join(lines) + "\n"


JAVA = "clients/java/src/main/java/io/ioka/munarium/client/model/OpenApiModels.java"


def java_type(t, aliases):
    if t.kind == "array":
        return f"List<{java_type(t.item, aliases)}>"
    if t.kind == "map":
        return f"Map<String, {java_type(t.item, aliases)}>"
    if t.kind == "ref":
        return (
            java_type(aliases[t.name], aliases)
            if t.name in aliases
            else t.name.replace("_", "")
        )
    return {
        "string": "String",
        "boolean": "Boolean",
        "number": "Double",
        "json": "JsonNode",
        "u32": "Long",
        "u64": "BigInteger",
        "i32": "Integer",
        "i64": "Long",
    }[t.kind]


def java_models(objects, aliases):
    lines = [
        "// SPDX-License-Identifier: Apache-2.0",
        "// Generated from OpenAPI by scripts/generate_client_models.py.",
        "package io.ioka.munarium.client.model;",
        "",
        "import com.fasterxml.jackson.annotation.JsonIgnoreProperties;",
        "import com.fasterxml.jackson.annotation.JsonProperty;",
        "import com.fasterxml.jackson.databind.JsonNode;",
        "import java.math.BigInteger;",
        "import java.util.List;",
        "import java.util.Map;",
        "",
        "public final class OpenApiModels {",
        "    private OpenApiModels() {}",
        "",
        "    private static void checkUnsigned(BigInteger value) {",
        "        if (value != null && (value.signum() < 0 || value.bitLength() > 64)) {",
        '            throw new IllegalArgumentException("Expected uint64");',
        "        }",
        "    }",
        "",
        "    private static void checkUnsigned(Long value) {",
        "        if (value != null && (value < 0 || value > 0xffff_ffffL)) {",
        '            throw new IllegalArgumentException("Expected uint32");',
        "        }",
        "    }",
    ]
    for name, members in objects.items():
        model = name.replace("_", "")
        lines.extend(
            [
                "",
                "    @JsonIgnoreProperties(ignoreUnknown = true)",
                f"    public record {model}(",
            ]
        )
        args = []
        checks = []
        for key, t in members.items():
            pascal = member_name(key)
            identifier = pascal[:1].lower() + pascal[1:]
            if identifier in {"class", "default"}:
                identifier += "Value"
            args.append(
                f'            @JsonProperty("{key}") {java_type(t, aliases)} {identifier}'
            )
            if t.kind in {"u32", "u64"}:
                checks.append(f"            checkUnsigned({identifier});")
            elif t.kind == "array" and t.item.kind in {"u32", "u64"}:
                checks.append(
                    f"            if ({identifier} != null) {identifier}.forEach(OpenApiModels::checkUnsigned);"
                )
        lines.append(",\n".join(args) + (") {" if checks else ") {}"))
        if checks:
            lines.extend([f"        public {model} {{", *checks, "        }", "    }"])
    lines.append("}")
    return "\n".join(lines) + "\n"


def main():
    document = json.loads((ROOT / OPENAPI).read_text(encoding="utf-8"))
    models = read_models(document["components"]["schemas"])
    (ROOT / PYTHON).write_bytes(python_models(*models).encode("utf-8"))

    (ROOT / RUST).write_bytes(rust_models(*models).encode("utf-8"))

    (ROOT / DOTNET).write_bytes(dotnet_models(*models).encode("utf-8"))

    (ROOT / JAVA).write_bytes(java_models(*models).encode("utf-8"))


if __name__ == "__main__":
    main()
