#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Audit release mentions, update hand-maintained copies and produce compatibility.json."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib
from collections import Counter
from itertools import zip_longest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PRODUCTS = ("server", "matrix", "lens")
# The Code Mode worker is part of Server and is released with it. Its own record
# exists because its source can be prepared one release ahead of Server's.
WORKER = "worker"
WORKER_DIR = "server/compute"
WORKER_COMPOSE = "server/docker-compose.code-mode.yml"
SOURCE = "prepared_source"
IMAGE = "published_image"
INSTALL_DOCS = (
    "README.md",
    "server/CONTAINER.md",
    "server/docs/guides/getting-started.md",
    "server/deploy/helm/munarium/README.md",
)
VERSION = re.compile(r"(?<![\d.])[0-9]+\.[0-9]+\.[0-9]+(?!\d|\.\d)")
STABLE = re.compile(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}")
TAG = re.compile(r"(?:iokaio/munarium(?:-(matrix|lens|compute))?:|image\.tag=['\"]?)([\w.-]+)")
NAME = re.compile(r"\b(server|matrix|lens)\b", re.IGNORECASE)
# Exclude dated records before considering even a syntactically valid install pin.
HISTORY = re.compile(
    r"(^|/)(CHANGELOG|HISTORY|RECORDED-RUN|release-notes[.-]|upgrade-|server-\d|"
    r"design/|history/|roadmap/|releases/|migrations?/|publication/|conformance/results/)"
    r"|^matrix/llms\.txt$|/guides/(dev-guide|datastore|releasing)\.md$"
)
EXAMPLE = re.compile(r"(^|/)(demo|fixtures?|examples?|tests?|conformance|lab|q01)(/|_)")
OTHER = re.compile(r"(^|/)(contract[s]?|release-tools|\.github|_proto)(/|$)|\.lock(file)?$")

# Versions of other products, each bound to one file, one name and one version.
GUEST = "server/compute/guest/THIRD-PARTY-NOTICES.txt"
ENGINE = "server/compute/engine/README.md"
OTHER_PRODUCTS = (
    (GUEST, "QuickJS-ng 0.19.0"),
    (GUEST, "https://github.com/quickjs-ng/quickjs/releases/tag/v0.19.0"),
    (GUEST, "dlmalloc version 2.8.6"),
    (GUEST, "* Version 2.8.6 Wed Aug 29 06:57:58 2012  Doug Lea"),
    (ENGINE, "QuickJS-ng 0.19.0"),
    (ENGINE, "Wasmtime 52.0.1"),
)


def version(value):
    if not isinstance(value, str) or not STABLE.fullmatch(value):
        raise ValueError(f"expected a stable major.minor.patch version, found {value!r}")
    return tuple(map(int, value.split(".")))


def paths(root: Path, product):
    """Include new, non-ignored files in Git. Also support clean source archives."""
    if (root / ".git").exists():
        names = subprocess.check_output(
            [
                "git",
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
                product or ".",
            ],
            cwd=root,
        )
        yield from sorted(set(os.fsdecode(names).split("\0")) - {""})
    else:
        for base, dirs, files in os.walk(root / (product or ".")):
            dirs[:] = sorted(
                set(dirs)
                - {
                    ".git",
                    ".venv",
                    "target",
                    "__pycache__",
                    "node_modules",
                    "scratch",
                    ".gradle",
                    ".terraform",
                }
            )
            for name in sorted(files):
                yield (Path(base) / name).relative_to(root).as_posix()


def read(root, path):
    file = root / path
    if file.resolve() != file.absolute():
        raise ValueError(f"{path}: expected a regular path without links")
    return file.read_bytes().decode("utf-8")


def unique_fields(pairs):
    data = {}
    for key, value in pairs:
        if key in data:
            raise ValueError(f"duplicate field {key}")
        data[key] = value
    return data


def load_versions(root, products, prepare):
    versions = {}
    for product in products:
        path = f"{product}/release-versions.json"
        try:
            data = json.loads(read(root, path), object_pairs_hook=unique_fields)
            if set(data) != {SOURCE, IMAGE}:
                raise ValueError(f"expected {SOURCE} and {IMAGE}")
            if product in prepare:
                data[SOURCE] = prepare[product]
            if version(data[IMAGE]) > version(data[SOURCE]):
                raise ValueError("published image is newer than source")
            versions[product] = data
        except (ValueError, KeyError, TypeError) as e:
            raise ValueError(f"{path}: {e}") from e
    if "server" in versions:
        versions[WORKER] = load_worker(root, versions["server"], prepare)
    return versions


def next_releases(value):
    major, minor, patch = version(value)
    return {f"{major}.{minor}.{patch + 1}", f"{major}.{minor + 1}.0", f"{major + 1}.0.0"}


def load_worker(root, server, prepare):
    """Read the worker's record. Preparing Server raises the worker with it."""
    path = f"{WORKER_DIR}/release-versions.json"
    try:
        data = json.loads(read(root, path), object_pairs_hook=unique_fields)
        if set(data) != {SOURCE, IMAGE}:
            raise ValueError(f"expected {SOURCE} and {IMAGE}")
        source = server[SOURCE]
        if "server" in prepare:
            if version(data[SOURCE]) > version(source):
                raise ValueError(
                    f"the worker is prepared for {data[SOURCE]}; a release of Server {source} "
                    "needs the same version in both"
                )
            data[SOURCE] = source
        version(data[SOURCE])
        if data[SOURCE] != source and data[SOURCE] not in next_releases(source):
            raise ValueError(
                f"expected {SOURCE} {source} like Server, or the next release, found {data[SOURCE]}"
            )
        if data[IMAGE] is None:
            if version(server[IMAGE]) >= version(data[SOURCE]):
                raise ValueError(f"Server {server[IMAGE]} is published, so its worker is too")
        elif version(data[IMAGE]) != version(server[IMAGE]):
            raise ValueError(f"expected {IMAGE} {server[IMAGE]} like Server, found {data[IMAGE]}")
        return data
    except (ValueError, KeyError, TypeError) as e:
        raise ValueError(f"{path}: {e}") from e


def worker_errors(root):
    """An empty chart tag follows the app version; the compose file builds the source."""
    chart = "server/deploy/helm/munarium/values.yaml"
    tags = re.findall(
        r"^compute:\r?\n(?:[ \t]+[^\n]*\n|\r?\n)*?  image:\r?\n(?:    [^\n]*\n)*?    tag: ([^\r\n]*)",
        read(root, chart),
        re.MULTILINE,
    )
    if tags != ['""']:
        yield f'{chart}:1: expected compute.image.tag "", which means the app version, found {tags}'
    compose = read(root, WORKER_COMPOSE)
    if compose.count("dockerfile: compute/Dockerfile") != 1 or re.search(
        r"BUILD_VERSION|image:[^\n]*compute", compose
    ):
        yield f"{WORKER_COMPOSE}:1: expected one build of compute/Dockerfile without a version or image"


def owner_commands(products):
    for p in products:
        yield f"{p}/Cargo.lock: cd {p} && cargo update --workspace --offline"
        if p != "lens":
            package = (
                "munarium-server"
                if p == "server"
                else "munarium-matrix-server --bin munarium-matrix"
            )
            yield f"{p}/docs/api/openapi.json: cd {p} && cargo run -p {package} -- openapi > docs/api/openapi.json"
    if "server" in products:
        yield f"{WORKER_DIR}/Cargo.lock: cd {WORKER_DIR} && cargo update --workspace --offline"
        yield "clients/server-api.json: python scripts/generate_server_api.py"
        yield "Server SDKs: python clients/check_compatibility.py"
        yield "Server contracts: python server/contract/mmp/publish.py --self-test"
        yield "Matrix pin: cd server && python tools/matrix_pin.py --check"
    if "matrix" in products:
        yield "Matrix client manifests and targets: cd matrix && python clients/check_compatibility.py"
        yield "Matrix contract: python matrix/contract/publish.py --check server/contract/matrix"
    yield "Other generated files: follow the generator named in the file header. Inspect with git log -- <path>."
    yield "History and migrations are immutable. Inspect with git log -- <path>."


# The suite record is generated data. The published client policies, contracts
# and test inputs below are read-only, including during --write.
PIN = "server/src/munarium-core/src/matrix_pin.rs"
EXPORT = "server/contract/matrix-consumer/matrix-consumer.json"
PROFILE = "lens/docs/reference/endpoint-profile.md"
SDK_RECORDS = {
    "server": "clients/compatibility.json",
    "matrix": "matrix/clients/compatibility.json",
}


def matrix_contract(root):
    pin = read(root, PIN)
    constants = dict(re.findall(r'^pub const (\w+): &str = "([^"]+)";', pin, re.MULTILINE))
    data = read(root, EXPORT)
    export = json.loads(data)
    wire = export["profile"]["wire_contract"]
    expected = {
        "CONTRACT_VERSION": wire["contract_version"],
        "BUNDLE_DIGEST": wire["bundle_digest"],
        "VERIFIED_SOURCE_COMMIT": wire["verified_source_commit"],
        "EXPORT_SHA256": hashlib.sha256(data.encode()).hexdigest(),
        "PROFILE_DIGEST": export["profile_digest"],
    }
    for key, value in expected.items():
        if constants.get(key) != value:
            line = pin[: pin.find(f"pub const {key}:")].count("\n") + 1
            raise ValueError(
                f"{PIN}:{line}: expected {key} {value} from {EXPORT}, found {constants.get(key)}"
            )
    lock = json.loads(read(root, "server/contract/matrix/contract.lock"))
    for key in ("contract_version", "bundle_digest"):
        if lock[key] != wire[key]:
            raise ValueError(
                f"server/contract/matrix/contract.lock: expected {key} {wire[key]}, found {lock[key]}"
            )
    for path in ("matrix/contract/VERSION", "server/contract/matrix/VERSION"):
        value = read(root, path).strip()
        if value != wire["contract_version"]:
            raise ValueError(f"{path}:1: expected {wire['contract_version']}, found {value}")
    return {
        **wire,
        "publisher_revision": constants["PUBLISHER_REVISION"],
        "profile_digest": export["profile_digest"],
        "export_sha256": expected["EXPORT_SHA256"],
    }


def lens_contract(root):
    files = {}
    for name in (
        "embed",
        "rerank",
        "reference-embed",
        "reference-rerank",
        "gte-embedding-reference",
    ):
        path = f"lens/tests/fixtures/{name}.json"
        data = read(root, path)
        body = json.loads(data)
        if name == "gte-embedding-reference":
            if not isinstance(body, list) or not body:
                raise ValueError(f"{path}: expected reference vector")
        else:
            key = "documents" if name.endswith("rerank") else "input"
            if (
                not body.get("model")
                or not body.get(key)
                or (key == "documents" and not body.get("query"))
            ):
                raise ValueError(f"{path}: expected a model and {key}")
        files[path] = hashlib.sha256(data.encode()).hexdigest()
    return {"profile": PROFILE, "status": "proposed", "version": None, "fixtures": files}


def compatibility(root, versions):
    support = {p: json.loads(read(root, path)) for p, path in SDK_RECORDS.items()}
    contracts = {
        "server": {"mmp_contract_major": support["server"]["mmp_contract_major"]},
        "matrix": matrix_contract(root),
        "lens": lens_contract(root),
    }
    for p in ("server", "matrix"):
        spec = json.loads(read(root, f"{p}/docs/api/openapi.json"))
        contracts[p]["openapi"] = spec["openapi"]
        contracts[p]["api_version"] = spec["info"]["version"]
    rows = []
    for p, record in support.items():
        transports = ["REST v1", "gRPC mmp.v1"] if p == "server" else ["REST v1"]
        for name, client in record["clients"].items():
            gap = (
                "The v1 evidence helpers require REST."
                if p == "server"
                else "No gRPC transport in the published Matrix SDKs."
            )
            rows.append(
                {
                    "service": p,
                    "version": record[f"target_{p}"],
                    "client": name,
                    "client_version": client["version"],
                    "transports": transports,
                    "state": "declared",
                    "evidence": [
                        SDK_RECORDS[p],
                        Path(SDK_RECORDS[p]).with_name("README.md").as_posix(),
                    ],
                    "gaps": [
                        gap,
                        "Support for a minor does not imply every operation exists on every patch.",
                    ],
                }
            )

    def integration(service, client, transport, evidence, gap):
        rows.append(
            {
                "service": service,
                "version": versions[service][SOURCE],
                "client": client,
                "client_version": versions[client][SOURCE],
                "transports": [transport],
                "state": "unverified",
                "evidence": evidence,
                "gaps": [gap],
            }
        )

    config = "matrix/src/munarium-matrix-server/src/config.rs"
    chart = "matrix/deploy/helm/munarium-matrix/values.yaml"
    target = re.findall(
        r'^const DEFAULT_TARGET_SERVER_VERSION: &str = "([^"]+)";', read(root, config), re.MULTILINE
    )
    raw = read(root, chart)
    pins = re.findall(r'^  lockstepVersion: "([^"]+)"', raw, re.MULTILINE)
    if len(target) != 1 or pins != target:
        n = raw[: raw.find("lockstepVersion:")].count("\n") + 1
        raise ValueError(
            f"{chart}:{n}: expected Server target from {config} {target}, found {pins}"
        )
    rows.append(
        {
            "service": "server",
            "version": target[0],
            "client": "matrix",
            "client_version": versions["matrix"][SOURCE],
            "transports": ["REST v1"],
            "state": "declared",
            "evidence": [config, chart],
            "gaps": ["Default Server target only. A deployment can override it."],
        }
    )
    integration(
        "matrix",
        "server",
        "REST v1",
        [PIN, EXPORT],
        "The consumer pin identifies a wire bundle. It does not qualify the service pair.",
    )
    integration(
        "lens",
        "server",
        "HTTP /v1/embeddings and /v1/rerank",
        [PROFILE, "server/docs/guides/lens.md"],
        "Fixture hashes identify local inputs and a reference vector. No published wire version or exact image-pair result.",
    )
    rust = tomllib.loads(read(root, "matrix/src/munarium-matrix-client/Cargo.toml"))["package"]
    rows.append(
        {
            "service": "matrix",
            "version": versions["matrix"][SOURCE],
            "client": rust["name"],
            "client_version": versions["matrix"][SOURCE]
            if rust["version"] == {"workspace": True}
            else rust["version"],
            "transports": ["REST v1"],
            "state": "unverified",
            "evidence": ["matrix/src/munarium-matrix-client/Cargo.toml"],
            "gaps": ["Workspace Rust client, unpublished."],
        }
    )
    return {
        "format": 1,
        "services": {p: versions[p] for p in PRODUCTS},
        "contracts": contracts,
        "support": support,
        "combinations": rows,
        "limitations": [
            "Declared rows identify client targets and the ranges in support. They do not certify releases.",
            "No exact released combination has test evidence in these inputs. Candidate runs are excluded.",
        ],
    }


def validate_record(record):
    """Format 1. The comparison with regenerated data also checks completeness."""
    if (
        not isinstance(record, dict)
        or type(record.get("format")) is not int
        or record["format"] != 1
    ):
        raise ValueError("expected format 1")
    for section, keys in (
        ("services", PRODUCTS),
        ("contracts", PRODUCTS),
        ("support", SDK_RECORDS),
    ):
        if not isinstance(record.get(section), dict) or set(record[section]) != set(keys):
            raise ValueError(f"invalid {section}")
    for p in PRODUCTS:
        for key in (SOURCE, IMAGE):
            version(record["services"][p][key])
    contracts = record["contracts"]
    for p in ("server", "matrix"):
        version(contracts[p]["api_version"])
        version(contracts[p]["openapi"])
    if type(contracts["server"]["mmp_contract_major"]) is not int:
        raise ValueError("invalid MMP contract major")
    matrix = contracts["matrix"]
    version(matrix["contract_version"])
    for field in (
        "publisher_revision",
        "verified_source_commit",
        "bundle_digest",
        "profile_digest",
        "export_sha256",
    ):
        size = 40 if field.endswith(("revision", "commit")) else 64
        if not re.fullmatch(rf"[a-f0-9]{{{size}}}", matrix[field]):
            raise ValueError(f"invalid Matrix {field}")
    fixtures = contracts["lens"]["fixtures"]
    if (
        not isinstance(fixtures, dict)
        or not fixtures
        or not all(re.fullmatch(r"[a-f0-9]{64}", digest) for digest in fixtures.values())
    ):
        raise ValueError("expected SHA-256 for every Lens fixture")
    for p, support in record["support"].items():
        if (
            not isinstance(support["policy"], str)
            or not support["policy"]
            or not support["clients"]
        ):
            raise ValueError(f"missing {p} support policy or clients")
        version(support[f"target_{p}"])
        for client in support["clients"].values():
            version(client["version"])
            minors = client[f"supported_{p}"]
            if (
                not isinstance(minors, list)
                or not minors
                or not all(re.fullmatch(r"\d+\.\d+", v) for v in minors)
            ):
                raise ValueError(f"invalid {p} support range")
    rows = record.get("combinations")
    if not isinstance(rows, list) or not rows:
        raise ValueError("expected combinations")
    for row in rows:
        if row.get("state") == "tested":
            raise ValueError(
                "tested requires an exact release receipt. No such evidence source is configured"
            )
        if row.get("state") not in ("declared", "unverified") or row.get("service") not in PRODUCTS:
            raise ValueError("invalid combination state or service")
        if not isinstance(row.get("client"), str) or not row["client"]:
            raise ValueError("expected a client name")
        version(row["version"])
        version(row["client_version"])
        for key in ("transports", "evidence", "gaps"):
            values = row.get(key)
            if (
                not isinstance(values, list)
                or not values
                or not all(isinstance(s, str) and s for s in values)
            ):
                raise ValueError(f"expected nonempty {key}")


def record_errors(root, versions, update, write):
    expected = compatibility(root, versions)
    validate_record(expected)
    content = json.dumps(expected, indent=2, ensure_ascii=False) + "\n"
    path = root / "compatibility.json"
    if path.is_symlink():
        raise ValueError(f"{path.name}: unexpected symbolic link")
    actual = read(root, path.name) if path.exists() else ""
    if content == actual:
        return []
    if update:
        print(f"Generate {path.name} from product and client records")
        if write:
            path.write_bytes(content.encode())
        return []
    errors = []
    try:
        validate_record(json.loads(actual))
    except (KeyError, ValueError, TypeError, AttributeError) as e:
        errors.append(f"{path.name}: {e}")
    for n, (want, got) in enumerate(zip_longest(content.split("\n"), actual.split("\n")), 1):
        if want != got:
            errors.append(f"{path.name}:{n}: expected {want!r}, found {got!r}")
            if not actual:
                break
    return errors


# Required fields have a cardinality as well as a value. Each pattern captures
# only the version so comments, quoting, other keys and line endings survive.
def fields(p):
    section = "package" if p == "lens" else r"workspace\.package"
    yield (
        "Cargo.toml",
        rf'^\[{section}\][^\n]*\n(?:[^\[\n][^\n]*\n|\n)*?version\s*=\s*"([^"]+)"',
        SOURCE,
    )
    if p == "lens":
        return
    chart = "deploy/helm/munarium" + ("-matrix" if p == "matrix" else "")
    yield "Dockerfile", r'^ARG BUILD_VERSION="([^"]+)"\r?$', SOURCE
    if p == WORKER:
        return
    yield chart + "/Chart.yaml", r'^appVersion: "([^"]+)"\r?$', SOURCE
    yield (
        chart + "/values.yaml",
        r'^image:\r?\n(?:[ \t]+[^\n]*\n|\r?\n)*?  tag: "([^"]+)"\r?$',
        IMAGE,
    )
    yield "docs/api/openapi.json", r'"info"\s*:\s*\{[\s\S]*?"version"\s*:\s*"([^"]+)"', SOURCE
    if p == "server":
        yield "CONTAINER.md", r"^### Last published image: (\S+)", IMAGE
    else:
        yield "clients/python/pyproject.toml", r'^version\s*=\s*"([^"]+)"', SOURCE
        yield "clients/java/build.gradle.kts", r'^version\s*=\s*"([^"]+)"', SOURCE
        yield "clients/dotnet/Directory.Build.props", r"<Version>([^<]+)</Version>", SOURCE
        yield "clients/python/src/munarium_matrix/__init__.py", r'^__version__ = "([^"]+)"', SOURCE
        yield (
            "clients/dotnet/src/Ioka.Munarium.Matrix.Client/MatrixClient.cs",
            r'TargetVersion = "([^"]+)"',
            SOURCE,
        )
        yield "clients/compatibility.json", r'"target_matrix"\s*:\s*"([^"]+)"', SOURCE


def context(path, line, token, default):
    """Return the owning product and a source field or an exclusion."""
    before = line[: token.start()]
    after = line[token.end() :]
    names = NAME.findall(before)
    p = names[-1].lower() if names else default
    for file, text in OTHER_PRODUCTS:
        at = token.start() - text.find(token[0])
        if path == file and token[0] in text and at >= 0 and line.startswith(text, at):
            return p, "other"
    if HISTORY.search(path) or path.endswith((".gitignore", "AGENTS.md")):
        return p, "historical"
    if OTHER.search(path) or "THIRD_PARTY_NOTICES" in path or "Dockerfile" in path:
        return p, "other"
    if re.search(
        r"(?:\.csproj|\.kts|\.props|requirements\.txt|Cargo\.toml|pyproject\.toml)$", path
    ) and not line.lstrip().startswith("#"):
        return p, "other"
    if EXAMPLE.search(path):
        return p, "example"
    if '"contract_version"' in before:
        return p, "other"
    if "lockstep confirmed server_version=" in before:
        return "server", "historical"
    if before.endswith('"version":"'):
        if path == "lens/docs/reference/endpoint-profile.md":
            return "lens", SOURCE
        if path == "matrix/docs/ai/run-with-docker.md":
            return "matrix", IMAGE
    if re.search(
        r"\b(from|since|before|until|starting in|prior to|introduced in) "
        r"(?:(?:Munarium )?(?:Server|Matrix|Lens) )?[\x60*v]*$",
        before,
        re.IGNORECASE,
    ):
        return p, "historical"
    if "was published on" in line or re.search(r"\b20\d\d-\d\d-\d\d\b|@sha256:", line):
        return p, "historical"
    if re.search(
        r"(?:current|prepared) (?:source )?version(?: is|:)? [*\x60]*$", before, re.IGNORECASE
    ):
        return p, SOURCE
    if re.search(
        r"checkout builds [*\x60]*$|workspace version is $|BUILD_VERSION=$|"
        r"app version [\x60]*$|deploys Matrix \x60$|(?:local-|dest=munarium-)$",
        before,
        re.IGNORECASE,
    ):
        return default, SOURCE
    if re.search(
        r"\b(current|prepared) (?:munarium )?(server|matrix|lens) "
        r"(?:version )?(?:is )?[*\x60v]*$",
        before,
        re.IGNORECASE,
    ):
        return p, SOURCE
    if re.search(
        r"(?:use|uses|the default is|defaults to) the published [*\x60]*$", before, re.IGNORECASE
    ) and re.match(r"\** image\b", after):
        return default, IMAGE
    if re.search(r"current (?:release|image) (?:is )?[*\x60]*$", before, re.IGNORECASE) or (
        re.match(r"[*\x60]* (is (?:the )?(current|published))", after, re.IGNORECASE)
        or "The current images are " in before
    ):
        return p, IMAGE
    if path == "README.md" and after.startswith("-cuda") and "munarium-lens:" in before:
        return "lens", IMAGE
    if path == "README.md" and re.search(r"^\[(Matrix|Lens) \*\*$", before):
        return p, IMAGE
    if "image.tag" in before and re.search(r"[\x60\"]$", before):
        return default, IMAGE
    if path == "lens/DOCKERHUB.md" and re.search(
        r"^(?:\| (?:CPU|CUDA) \||For the CUDA image use the) \x60$", before
    ):
        return "lens", IMAGE
    if path == "matrix/CONTAINER.md" and ("The current release." in after or "newest" in before):
        return "matrix", IMAGE
    if path.startswith(("clients/", "matrix/clients/")) or "client" in line.lower():
        return p, "other"
    if re.search(
        r"\b(?:contract|chart|dependency|dependencies|openapi|rust-version|sdk)\b",
        line,
        re.IGNORECASE,
    ):
        return p, "other"
    if re.search(r"\b(example|sample|fixture)\b", line, re.IGNORECASE):
        return p, "example"
    if re.search(r"\b(current|prepared) (server|matrix|lens)\b", line, re.IGNORECASE):
        return p, "unknown"
    if line.strip().startswith(("#", "//", "--", "/*")) and path.endswith(
        (".rs", ".proto", ".py", ".ps1", ".sql", ".tpl", ".yaml", ".yml")
    ):
        return p, "historical"
    if re.match(r"\s*image:\s", line):
        return p, "other"
    if (
        path not in ("matrix/CONTAINER.md", "matrix/docs/ai/README.md")
        and re.fullmatch(
            r"\s*(?:(?:Munarium )?(?:Server|Matrix|Lens) )?[\x60*v]*", before, re.IGNORECASE
        )
        and not after.strip(" .\x60*\r\n")
    ):
        return p, "unknown"
    if re.search(
        r'"(?:server|matrix|lens|release|prepared_source|published_image)"\s*:\s*"$',
        before,
        re.IGNORECASE,
    ):
        return p, "unknown"
    if re.search(r"(^|/)(src|tools|scripts|deploy|proto)/", path):
        return p, "historical" if path.endswith((".rs", ".proto", ".tpl")) else "other"
    if re.search(
        r'["\x27]?(?:server|matrix|lens|product|release)?_?version["\x27]?\s*[:=]\s*["\x27]?$',
        before,
        re.IGNORECASE,
    ) and not path.endswith(("Cargo.toml", "openapi.json")):
        return p, "unknown"
    if path.endswith((".toml", ".json", ".csproj", ".kts", ".properties", ".svg", ".css")):
        return p, "other"
    if path.endswith((".md", ".txt")) and (
        re.match(
            r"^(?:(?:server|matrix|lens)/)?docs/(?:[^/]+/|(?:README|monorepo|marketplaces|reorg-map|contract-publication|errors|roadmap|embedded-support|panic-boundaries|security-posture|tokenbudgets)\.md)",
            path,
        )
        or path
        in {
            "README.md",
            "server/README.md",
            "matrix/README.md",
            "lens/README.md",
            "server/CONTAINER.md",
            "matrix/CONTAINER.md",
            "lens/DOCKERHUB.md",
            "llms.txt",
        }
    ):
        return p, "historical"
    return p, "unknown"


class Audit:
    def __init__(self, root, versions):
        self.root = root
        self.versions = versions
        self.errors = []
        self.pending = []
        self.changes = {}
        self.counts = Counter()
        self.seen = set()

    def scan(self, path, text, required=()):
        default = path.split("/")[0]
        if default not in PRODUCTS:
            default = "server"
        directory = default
        if path.startswith(WORKER_DIR + "/"):
            default, directory = WORKER, WORKER_DIR
        fields_at = {}
        edits = {}
        self.seen.add(path)
        protected = (
            path.endswith((".lock", "/openapi.json", "/server-api.json"))
            or path.startswith(("matrix/clients/", "clients/"))
            or re.search(r"(^|[./_-])(generated|autogen)([./_-]|$)", path, re.IGNORECASE)
            or re.search(r"@generated|generated (?:by|from)|do not edit", text[:300], re.IGNORECASE)
        )

        def mark(start, found, product, key):
            fields_at[start] = (product, key)
            if product not in self.versions:
                return
            expected = self.versions[product][key]
            if found == expected:
                return
            n = text.count("\n", 0, start) + 1
            if expected is None:
                self.errors.append(f"{path}:{n}: no {product} image is published, found {found}")
                return
            problem = f"{path}:{n}: expected {product} {key} {expected}, found {found}"
            if not protected:
                edits[start] = (found, expected)
            else:
                self.pending.append(problem)

        for pattern, key in required:
            matches = list(re.finditer(pattern, text, re.MULTILINE))
            if len(matches) != 1:
                self.errors.append(
                    f"{path}:1: expected one {key} declaration, found {len(matches)}"
                )
            for item in matches:
                mark(item.start(1), item[1], default, key)
        if path == f"{directory}/release-versions.json":
            for m in re.finditer(r'"(prepared_source|published_image)"\s*:\s*"([^"]+)"', text):
                mark(m.start(2), m[2], default, m[1])
        if path == f"{directory}/Cargo.lock":
            packages = tomllib.loads(text)["package"]
            parts = list(re.finditer(r"^\[\[package\]\]", text, re.MULTILINE))
            if len(parts) != len(packages) or not any("source" not in pkg for pkg in packages):
                raise ValueError(f"{path}: expected local Cargo packages")
            for part, pkg in zip(parts, packages):
                if "source" not in pkg:
                    m = re.compile(r'^version = "([^"]+)"', re.MULTILINE).search(text, part.end())
                    if not m or m[1] != pkg["version"]:
                        raise ValueError(f"{path}: expected a package version")
                    shared = default == WORKER and pkg["name"].startswith("munarium-")
                    mark(m.start(1), m[1], "server" if shared else default, SOURCE)
        if path == "matrix/clients/compatibility.json":
            for m in re.finditer(r'"version"\s*:\s*"([^"]+)"', text):
                mark(m.start(1), m[1], "matrix", SOURCE)

        pins = 0
        start = 0
        for line in text.splitlines(keepends=True):
            if (
                ("iokaio/munarium" in line or "image.tag" in line)
                and not (HISTORY.search(path) or OTHER.search(path) or EXAMPLE.search(path))
                and not re.search(
                    r"\b20\d\d-\d\d-\d\d\b|\b(?:formerly|previously|historical)\b",
                    line,
                    re.IGNORECASE,
                )
            ):
                for tag in TAG.finditer(line):
                    if (
                        ("--tag " in line and tag[0].startswith("iokaio/"))
                        or "@sha256:" in line
                        or "previous example" in line
                        or "MIRROR_IDENTITY" in line
                        or (tag[2] == "local" and default == "matrix")
                    ):
                        continue
                    p = tag[1] or ("server" if "munarium:" in tag[0] else default)
                    if p == "compute":
                        p = WORKER
                    found = tag[2].rstrip(".")
                    if p == "lens":
                        found = found.removesuffix("-cuda")
                    if p == "server":
                        pins += 1
                    mark(start + tag.start(2), found, p, IMAGE)
            for token in VERSION.finditer(line) if "." in line else ():
                pos = start + token.start()
                if pos not in fields_at:
                    p, key = context(path, line, token, default)
                    if key in (SOURCE, IMAGE):
                        mark(pos, token[0], p, key)
                    elif key == "unknown":
                        n = text.count("\n", 0, pos) + 1
                        self.errors.append(f"{path}:{n}: expected classification, found {token[0]}")
                else:
                    p, key = fields_at[pos]
                kind = "current" if key in (SOURCE, IMAGE) else key
                self.counts[p, kind, token[0]] += 1
            start += len(line)
        if path in INSTALL_DOCS and not pins:
            self.errors.append(f"{path}:1: expected a published image installation pin, found none")
        if edits:
            self.changes[path] = (text, edits)

    def report(self, update=False, write=False):
        errors = self.errors.copy()
        if update:
            for line in self.pending:
                print("Pending owner update:", line)
        else:
            errors.extend(self.pending)
        for path, (text, edits) in self.changes.items():
            for pos, (found, expected) in sorted(edits.items(), reverse=True):
                n = text.count("\n", 0, pos) + 1
                message = f"{path}:{n}: expected {expected}, found {found}"
                if update:
                    print(message)
                else:
                    errors.append(message)
                text = text[:pos] + expected + text[pos + len(found) :]
            if write and not self.errors:
                (self.root / path).write_bytes(text.encode())
        return errors


def inspect(root, versions, product=None):
    audit = Audit(root, versions)
    rules = {}
    for p in versions:
        directory = WORKER_DIR if p == WORKER else p
        rules[f"{directory}/Cargo.lock"] = []
        for name, pattern, key in fields(p):
            rules.setdefault(f"{directory}/{name}", []).append((pattern, key))
    if "server" in versions:
        for name in INSTALL_DOCS:
            if not product or name.startswith("server/"):
                rules.setdefault(name, [])
        if not product:
            rules["clients/server-api.json"] = [(r'"server_version"\s*:\s*"([^"]+)"', SOURCE)]
            rules["clients/compatibility.json"] = []
    for path in paths(root, product):
        if path == "compatibility.json":
            continue
        try:
            file = root / path
            if file.is_symlink() or (hasattr(file, "is_junction") and file.is_junction()):
                raise ValueError("expected regular file, found symbolic link")
            if file.is_dir():
                continue
            with file.open("rb") as stream:
                head = stream.read(8192)
                if b"\0" in head:
                    continue
                data = head + stream.read()
            if (
                path not in rules
                and not re.search(rb"[0-9]\.[0-9]+\.[0-9]", data)
                and b"iokaio/munarium" not in data
                and b"image.tag=" not in data
            ):
                continue
            text = data.decode("utf-8")

            if path.endswith("/Cargo.toml") and path.split("/")[0] in versions:
                tomllib.loads(text)
            if path in rules and path.endswith(".json"):
                doc = json.loads(text)
                if path.endswith("/openapi.json"):
                    version(doc["info"]["version"])
                if path == "clients/compatibility.json":
                    target = version(doc["target_server"])
                    source = version(versions["server"][SOURCE])
                    if target[:2] != source[:2] or target > source:
                        n = text[: text.index('"target_server"')].count("\n") + 1
                        audit.errors.append(
                            f"{path}:{n}: expected existing patch of {versions['server'][SOURCE]} minor, found {doc['target_server']}"
                        )
            audit.scan(path, text, rules.get(path, ()))
        except (ValueError, KeyError, TypeError, OSError) as e:
            audit.errors.append(f"{path}: {e}")
    for path in sorted(rules.keys() - audit.seen):
        audit.errors.append(f"{path}:1: expected release input, found none")
    if WORKER in versions:
        audit.errors.extend(worker_errors(root))
    return audit


def check(root: Path, products=PRODUCTS):
    try:
        versions = load_versions(root, products, {})
        errors = inspect(root, versions).report()
        if products == PRODUCTS:
            errors.extend(record_errors(root, versions, False, False))
        return errors
    except (OSError, ValueError, TypeError, KeyError, AttributeError) as e:
        return [str(e)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT, help="clean checkout or source archive")
    parser.add_argument("--product", choices=PRODUCTS, help="check only this directory")
    parser.add_argument("--inventory", action="store_true", help="count version tokens by kind")
    parser.add_argument("--prepare", metavar="PRODUCT=X.Y.Z", help="set a prepared source version")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--dry-run", action="store_true")
    modes.add_argument("--write", action="store_true")
    args = parser.parse_args()
    root = args.root.resolve()
    products = (args.product,) if args.product else PRODUCTS
    prepare = {}
    update = args.dry_run or args.write
    if args.prepare:
        product, _, value = args.prepare.partition("=")
        if product not in products or not update:
            parser.error(
                "use --prepare PRODUCT=X.Y.Z with the matching product and --dry-run or --write"
            )
        prepare[product] = value
    try:
        versions = load_versions(root, products, prepare)
        audit = inspect(root, versions, args.product)
        if args.inventory:
            for p in versions:
                for current in sorted(set(versions[p].values()) - {None}):
                    print(
                        p,
                        current,
                        {
                            k: audit.counts[p, k, current]
                            for k in ("current", "historical", "example", "other", "unknown")
                        },
                    )
        if update:
            for command in owner_commands(products):
                print(command)
        errors = audit.report(update, args.write)
        if not args.product and not errors:
            if update and audit.pending:
                print(
                    "Run the owner commands, then python scripts/check_release_versions.py --write to refresh compatibility.json"
                )
            else:
                errors.extend(record_errors(root, versions, update, args.write))
    except (
        ValueError,
        TypeError,
        KeyError,
        AttributeError,
        OSError,
        subprocess.CalledProcessError,
    ) as e:
        errors = [str(e)]
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print(
        "check_release_versions: "
        + (
            "dry run complete"
            if args.dry_run
            else "hand-maintained files updated"
            if args.write
            else "versions agree"
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
