# SPDX-License-Identifier: Apache-2.0
"""Check management routes and response fields against the pinned Matrix OpenAPI."""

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
        row = re.match(r'\s+\w+: "(/[^"]+)" => (\w+), .* (list|named|WRITE|LONG_ACTION);', line)
        if row:
            path, dto, operation = row.groups()
            routes["get" if operation in ("list", "named") else "post", path] = dto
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
            members[wire] = rust_type.removeprefix("Option<").removesuffix(">") if rust_type.startswith("Option<") else rust_type
        structs[name] = members
    return structs


def resolve(schema, doc):
    if "$ref" in schema:
        node = doc
        for key in schema["$ref"].removeprefix("#/").split("/"):
            node = node[key]
        return resolve(node, doc)
    for alternatives in ("oneOf", "anyOf", "allOf"):
        if alternatives in schema:
            children = [resolve(child, doc) for child in schema[alternatives]]
            return next((child for child in children if child.get("type") != "null"), {})
    return schema


def schema_errors(doc, structs, schema, dto, at):
    schema = resolve(schema, doc)
    if dto.startswith("Vec<"):
        if "items" not in schema:
            yield f"{at}: array items missing"
        else:
            yield from schema_errors(doc, structs, schema["items"], dto[4:-1], at + "[]")
    elif dto in structs:
        properties = schema.get("properties", {})
        for field, child in structs[dto].items():
            field_path = f"{at}.{field}"
            if field not in properties:
                yield f"{field_path}: field missing"
            else:
                yield from schema_errors(doc, structs, properties[field], child, field_path)


def errors(doc, source, dto_source):
    structs = fields(dto_source)
    for (method, route), dto in operations(source).items():
        label = f"{method.upper()} {route}"
        op = doc["paths"].get(route, {}).get(method)
        if op is None:
            yield f"{label}: operation missing"
            continue
        if route == "/v1/journal":
            params = {p["name"] for p in op.get("parameters", []) if p.get("in") == "query"}
            missing = {"kind", "source", "asset", "refusals", "from", "to", "request_id", "cursor"} - params
            if missing:
                yield f"{label}: missing query parameters {', '.join(sorted(missing))}"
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
