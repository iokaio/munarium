# SPDX-License-Identifier: Apache-2.0
"""Check management routes and response shapes against the pinned Matrix OpenAPI."""

import json
import re
import sys

from matrix_pin import SERVER, git, pin_matrix_root, tracked_values

CLIENT = SERVER / "src/munarium-server/src/matrix_mgmt.rs"
DTO = CLIENT.with_suffix("") / "dto.rs"

ASSETS = ("datasources", "document-sources", "contracts", "query-documents", "metricviews", "dataviews", "mappings")
METHODS = {
    ("get", "/readyz"): "ReadyResponse",
    ("get", "/version"): "VersionResponse",
    ("get", "/v1/whoami"): "WhoAmIResponse",
    ("get", "/v1/journal"): "JournalListResponse",
    ("post", "/v1/assets"): "ApplyResponse",
    ("post", "/v1/assets/validate"): "ValidateResponse",
    ("post", "/v1/datasources/{name}/introspect"): "IntrospectResponse",
    ("post", "/v1/document-sources/{name}/reset-pass"): "ResetPassResponse",
    ("post", "/v1/query-documents/{name}/runs"): "JobAccepted",
    ("post", "/v1/mappings/{name}/promote"): "PromotionStatus",
    ("post", "/v1/mappings/{name}/demote"): "PromotionStatus",
    ("post", "/v1/mappings/{name}/rollback"): "RollbackResponse",
}
for kind in ASSETS:
    METHODS["get", f"/v1/{kind}"] = "AssetListResponse"
    METHODS["get", f"/v1/{kind}/{{name}}"] = "text/yaml"
for kind in ("contracts", "metricviews", "dataviews"):
    METHODS["post", f"/v1/{kind}/{{name}}/verify"] = "VerifyResponse"


def operations(source):
    routes = dict(METHODS)
    for line in source.splitlines():
        row = re.match(
            r'\s+\w+: "(/[^"]+)" => (\w+), .* (?:(list|named)|(?:WRITE|LONG_ACTION), (?:Rw|Mgmt));$',
            line,
        )
        if row:
            path, dto, read = row.groups()
            routes["get" if read else "post", path] = dto
    declared = set(re.findall(r'"(/(?:v1/|version|readyz)[^"]*)"', source))
    if declared != {path for _, path in routes}:
        raise ValueError("Matrix management route list differs from the client")
    return routes


def fields(source):
    """Collect DTO field names and child types, including their serde casing."""
    structs = {}
    for match in re.finditer(r'((?:#\[[^\n]+\]\n)*)pub struct (\w+) \{\n(.*?)^}', source, re.M | re.S):
        attrs, name, body = match.groups()
        members = {}
        for field, rust_type in re.findall(r'^    pub (\w+): ([^\n]+),$', body, re.M):
            wire = field
            if 'rename_all = "camelCase"' in attrs:
                first, *tail = field.split("_")
                wire = first + "".join(word.title() for word in tail)
            members[wire] = rust_type
        structs[name] = members
    return structs


JSON_SCALARS = {
    "String": "string",
    "chrono::DateTime<chrono::Utc>": "string",
    "bool": "boolean",
    "f32": "number",
    "f64": "number",
    **{f"{prefix}{width}": "integer" for prefix in ("u", "i") for width in (8, 16, 32, 64, 128)},
    "usize": "integer",
    "isize": "integer",
}


def schema_variants(doc, schema):
    """Follow references and expand the unions used for nullable fields."""
    if schema.get("nullable"):
        yield {"type": "null"}
    if "$ref" in schema:
        pointer = schema["$ref"]
        if not pointer.startswith("#/"):
            raise ValueError(f"unsupported OpenAPI schema reference: {pointer}")
        node = doc
        for key in pointer[2:].split("/"):
            node = node[key.replace("~1", "/").replace("~0", "~")]
        yield from schema_variants(doc, node)
        return
    for keyword in ("oneOf", "anyOf"):
        if keyword in schema:
            for branch in schema[keyword]:
                yield from schema_variants(doc, branch)
            return
    if "allOf" in schema:
        if len(schema["allOf"]) != 1:
            raise ValueError("unsupported multi-schema allOf in Matrix response")
        yield from schema_variants(doc, schema["allOf"][0])
        return
    kinds = schema.get("type")
    if isinstance(kinds, list):
        for kind in kinds:
            yield {**schema, "type": kind}
    else:
        yield schema


def schema_errors(doc, structs, schema, dto, at):
    # Option accepts both null and a value. A producer can omit null from
    # its schema, as Matrix does for the pre-1.6 capabilities compatibility
    # field. A non-Option DTO cannot accept a producer's explicit null.
    nullable = dto.startswith("Option<")
    if nullable:
        dto = dto[7:-1]
    if dto == "serde_json::Value":
        return
    if dto in structs:
        expected = "object"
    elif dto.startswith("Vec<"):
        expected = "array"
    else:
        expected = JSON_SCALARS.get(dto)
        if expected is None:
            raise ValueError(f"unknown Server DTO type {dto} at {at}")

    seen = set()
    for variant in schema_variants(doc, schema):
        actual = variant.get("type")
        if actual == "null":
            if not nullable:
                yield f"{at}: null is not accepted by {dto}"
            continue
        seen.add(actual)
        if actual != expected:
            yield f"{at}: expected {expected}, found {actual or 'unspecified JSON type'}"
            continue
        if expected == "array":
            if "items" not in variant:
                yield f"{at}: array items missing"
            else:
                yield from schema_errors(doc, structs, variant["items"], dto[4:-1], at + "[]")
        elif expected == "object":
            properties = variant.get("properties", {})
            for field, child in structs[dto].items():
                field_path = f"{at}.{field}"
                if field not in properties:
                    yield f"{field_path}: field missing"
                else:
                    yield from schema_errors(doc, structs, properties[field], child, field_path)
    if not seen:
        yield f"{at}: missing {expected} variant"


def errors(doc, source, dto_source):
    structs = fields(dto_source)
    for (method, route), dto in operations(source).items():
        label = f"{method.upper()} {route}"
        op = doc["paths"].get(route, {}).get(method)
        if op is None:
            yield f"{label}: operation missing"
            continue
        query_fields = {
            "/v1/journal": {"kind", "source", "asset", "refusals", "from", "to", "request_id", "cursor"},
            "/v1/document-sources/{name}/reset-pass": {"expectedAssetRef", "expectedEnumerationId"},
        }.get(route)
        if query_fields:
            params = {p["name"] for p in op.get("parameters", []) if p.get("in") == "query"}
            missing = query_fields - params
            if missing:
                yield f"{label}: missing query parameters {', '.join(sorted(missing))}"
        request_dto = {
            ("post", "/v1/query-documents/{name}/runs"): "RunSliceRequest",
            ("post", "/v1/mappings/{name}/promote"): "PromoteRequest",
            ("post", "/v1/mappings/{name}/demote"): "DecisionRequest",
            ("post", "/v1/mappings/{name}/rollback"): "DecisionRequest",
        }.get((method, route))
        if request_dto:
            request_schema = op.get("requestBody", {}).get("content", {}).get("application/json", {}).get("schema")
            if request_schema is None:
                yield f"{label}: request schema missing ({request_dto})"
            else:
                yield from schema_errors(doc, structs, request_schema, request_dto, label + " request")
        response = next((value for status, value in op["responses"].items() if status.startswith("2")), {})
        if dto == "text/yaml":
            if "text/yaml" not in response.get("content", {}):
                yield f"{label}: text/yaml response missing"
            continue
        schema = response.get("content", {}).get("application/json", {}).get("schema")
        if schema is None:
            yield f"{label}: response schema missing ({dto})"
        else:
            if dto not in structs:
                raise ValueError(f"unknown Server DTO {dto}")
            yield from schema_errors(doc, structs, schema, dto, label)


def main():
    try:
        matrix = pin_matrix_root()
        revision = tracked_values()["publisher_revision"]
        if git(matrix, "rev-parse", "HEAD") != revision:
            raise ValueError(f"Matrix management OpenAPI unavailable: expected pinned checkout at {revision}")
        path = matrix / "docs/api/openapi.json"
        if git(matrix, "status", "--porcelain", "--", "docs/api/openapi.json"):
            raise ValueError("Matrix management OpenAPI unavailable: pinned file has local changes")
        problems = list(errors(json.loads(path.read_text(encoding="utf-8")), CLIENT.read_text(encoding="utf-8"), DTO.read_text(encoding="utf-8")))
        if problems:
            print("\n".join(problems), file=sys.stderr)
            return 1
    except FileNotFoundError as error:
        print(f"Matrix management OpenAPI unavailable: {error}", file=sys.stderr)
        return 3
    except (ValueError, KeyError) as error:
        print(error, file=sys.stderr)
        return 1
    print(f"Matrix management OpenAPI matches the client at {revision}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
