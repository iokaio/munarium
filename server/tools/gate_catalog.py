# SPDX-License-Identifier: Apache-2.0
"""Portable gate commands shared by local receipts and independent CI jobs."""

import argparse
import fnmatch
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

from check_retention_inventory import split_fields

ROOT = Path(__file__).resolve().parents[2]
CATALOG = Path(__file__).with_name("gate-catalog.json")
CRATE_TABLE = "server/docs/concepts/architecture.md"
CRATE_TABLE_HEADER = "| Crate | Depends on | Must never depend on |"


def load(path=CATALOG):
    data = json.loads(path.read_text(encoding="utf-8"))
    if data["schema_version"] != 1 or not data["steps"]:
        raise ValueError("unsupported or empty catalog")
    seen = set()
    for step in data["steps"]:
        if not step["id"] or step["id"] in seen:
            raise ValueError("duplicate or empty step id")
        if step["required"] is not True:
            raise ValueError("gates must remain required")
        if any(dep not in seen for dep in step["depends_on"]):
            raise ValueError("missing, cyclic or out-of-order dependency")
        if step["cwd"] not in (".", "server"):
            raise ValueError("unsupported working directory")
        if not step["commands"] or not step["prerequisites"]:
            raise ValueError("missing commands or prerequisites")
        for command in step["commands"]:
            if not command or not all(isinstance(arg, str) and arg for arg in command):
                raise ValueError("invalid argument array")
        seen.add(step["id"])
    return data


def execute(step, root=ROOT, run=subprocess.run):
    for tool in step["prerequisites"]:
        if tool != "py" and not shutil.which(tool):
            raise RuntimeError(f"{step['id']}: required tool unavailable: {tool}")
    for command in step["commands"]:
        argv = [sys.executable if arg == "{python}" else arg for arg in command]
        result = run(argv, cwd=root / step["cwd"], check=False)
        if result.returncode:
            raise RuntimeError(f"{step['id']}: command failed ({result.returncode})")


def dependency_names(output, crate):
    lines = output.splitlines()
    # A successful but empty/malformed cargo result is not a dependency proof.
    if not lines or any(not re.match(r"^[\w-]+ v\d", line) for line in lines):
        raise ValueError("empty or malformed cargo tree")
    names = {line.split()[0] for line in lines}
    if crate not in names:
        raise ValueError("cargo tree omitted the requested crate")
    return names


def crate_table(text):
    """Read the crate table of the architecture page as {crate: rule}.

    Only names in backticks count. A first cell names one crate. A second cell
    that starts with "only" lists every direct dependency; any other second cell
    lists every direct workspace dependency and may leave out external ones. A
    third cell lists forbidden names, where a trailing `*` matches a prefix.
    """
    lines = text.splitlines()
    if lines.count(CRATE_TABLE_HEADER) != 1:
        raise ValueError("crate table missing or repeated")
    rows = {}
    start = lines.index(CRATE_TABLE_HEADER) + 1
    if lines[start : start + 1] != ["|---|---|---|"]:
        raise ValueError("crate table is malformed")
    for line in lines[start + 1 :]:
        if not line.startswith("|"):
            break
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if len(cells) != 3:
            raise ValueError(f"crate table row is malformed: {line}")
        crates, depends, banned = (re.findall(r"`([^`]+)`", cell) for cell in cells)
        if len(crates) != 1 or crates[0] in rows:
            raise ValueError(f"crate table row is malformed or repeated: {line}")
        # An empty cell must say so; text without a name would check nothing.
        if (not depends and cells[1] != "nothing") or not banned:
            raise ValueError(f"crate table row names no crate to check: {line}")
        if any(not re.fullmatch(r"[\w-]+\*?", name) for name in depends + banned):
            raise ValueError(f"crate table row has an invalid name: {line}")
        rows[crates[0]] = {
            "depends": set(depends),
            "only": cells[1].startswith("only ") or cells[1] == "nothing",
            "banned": banned,
        }
    if not rows:
        raise ValueError("crate table is empty")
    return rows


def normal_graph(metadata, server):
    """Return ({crate: direct normal dependencies}, all edges) from cargo metadata.

    The graph covers every target and every feature, unlike `cargo tree`, whose
    default is the host and the default features.
    """
    packages = {package["id"]: package for package in metadata["packages"]}
    edges = {}
    for node in metadata["resolve"]["nodes"]:
        edges[node["id"]] = {
            dep["pkg"]
            for dep in node["deps"]
            # Cargo writes null for a normal dependency. Anything that is not
            # a development or build dependency counts as normal.
            if any(kind["kind"] not in ("dev", "build") for kind in dep["dep_kinds"])
        }
    source = (server / "src").resolve()
    crates = {
        packages[member]["name"]: member
        for member in metadata["workspace_members"]
        if source in Path(packages[member]["manifest_path"]).resolve().parents
    }
    if not crates:
        raise ValueError("cargo metadata lists no crate under server/src")
    names = {key: package["name"] for key, package in packages.items()}
    return crates, names, edges


def check_crate_table(text, metadata, server):
    """Compare every crate and every row of the table with the resolved graph."""
    rows = crate_table(text)
    crates, names, edges = normal_graph(metadata, server)
    problems = [f"{name}: no row" for name in sorted(crates.keys() - rows.keys())]
    problems += [f"{name}: no such crate" for name in sorted(rows.keys() - crates)]
    workspace = {names[member] for member in metadata["workspace_members"]}
    for crate in sorted(rows.keys() & crates.keys()):
        rule = rows[crate]
        direct = {names[key] for key in edges[crates[crate]]}
        reached, pending = set(), [crates[crate]]
        while pending:
            for key in edges[pending.pop()] - reached:
                reached.add(key)
                pending.append(key)
        # A crate of this name from a registry counts as a workspace crate.
        extra = {
            name
            for name in direct
            if rule["only"] or name in workspace or name.startswith("munarium-")
        }
        for name in sorted(extra - rule["depends"]):
            problems.append(f"{crate}: depends on {name}, which its row omits")
        for name in sorted(rule["depends"] - direct):
            problems.append(f"{crate}: its row names {name}, not a dependency")
        for name in sorted({names[key] for key in reached}):
            if any(fnmatch.fnmatchcase(name, pattern) for pattern in rule["banned"]):
                problems.append(f"{crate}: reaches forbidden {name}")
    if problems:
        raise ValueError(
            f"{CRATE_TABLE} differs from the crate graph:\n  " + "\n  ".join(problems)
        )


def boundaries(kind, root=ROOT, run=subprocess.run):
    server = root / "server"
    policy = load()["boundaries"]
    if kind in ("crates", "datastore"):
        for crate, rule in policy.items():
            if (crate == "munarium-datastore") != (kind == "datastore"):
                continue
            result = run(
                [
                    "cargo",
                    "tree",
                    "-p",
                    crate,
                    "-e",
                    "normal",
                    "--prefix",
                    "none",
                    *rule["features"],
                ],
                cwd=server,
                capture_output=True,
                text=True,
                check=True,
            )
            names = dependency_names(result.stdout, crate)
            bad = names.intersection(rule["banned"])
            if "workspace_allow" in rule:
                bad |= {name for name in names if name.startswith("munarium-")} - set(
                    rule["workspace_allow"]
                )
            if bad:
                raise ValueError(f"boundary violation: {crate}: {sorted(bad)}")
    if kind == "crates":
        result = run(
            [
                "cargo",
                "metadata",
                "--locked",
                "--all-features",
                "--format-version",
                "1",
            ],
            cwd=server,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=True,
        )
        check_crate_table(
            (root / CRATE_TABLE).read_text(encoding="utf-8"),
            json.loads(result.stdout),
            server,
        )
    elif kind == "retrieval":
        source = server / "src/munarium-server/src"
        files = [path for path in source.rglob("*") if path.is_file()]
        if not files or not (source / "state.rs").is_file():
            raise ValueError("retrieval source tree missing")
        for path in files:
            if (
                path != source / "state.rs"
                and "munarium_retrieval_pg" in path.read_text(encoding="utf-8")
            ):
                raise ValueError(
                    f"retrieval boundary violation: {path.relative_to(root)}"
                )
    elif kind == "migrations":
        files = [
            path
            for path in (server / "src/munarium-store-pg/migrations").rglob("*")
            if path.is_file()
        ]
        if not files:
            raise ValueError("migration tree missing")
        for path in files:
            if destructive_ddl(path.read_text(encoding="utf-8")):
                raise ValueError(f"destructive DDL: {path.relative_to(root)}")


ALTER_TABLE = r"\balter\s+table\s+(?:if\s+exists\s+)?(?:only\s+)?"
SQL_LITERAL = re.compile(
    r"""--[^\n]*|/\*.*?\*/|"(?:[^"]|"")*"|'(?:''|[^'])*'|"""
    r"(?P<do>\bdo\s+)?(?P<tag>\$\w*\$)(?P<body>.*?)(?P=tag)",
    re.I | re.S,
)
DROP_CONSTRAINT = re.compile(r"drop\s+constraint\s+(?P<optional>if\s+exists\s+)?(\w+)", re.I)
ADD_CHECK = re.compile(r"add\s+constraint\s+(\w+)\s+check\s*\(.+\)", re.I | re.S)


def destructive_ddl(sql):
    """Check static migration DDL, including the executable DO blocks in 0082.

    Within a multi-action ALTER, each drop needs an adjacent same-name CHECK.
    Standalone constraint drops can be replaced later in the same migration.
    """
    blocks = []
    unsupported = False

    def mask(match):
        nonlocal unsupported
        text = match[0]
        if text.startswith(("/*", "--")):
            # Nested block comments are outside the migration dialect.
            if text.startswith("/*") and "/*" in text[2:]:
                unsupported = True
        elif match["do"]:
            blocks.append(match["body"])
        elif "\\'" in text or re.search(
            r"\bdrop\s+(table|column)\b|\balter\s+table\b[^;]*\bdrop\b", text, re.I
        ):
            # Never lose a potential drop in opaque code (functions, EXECUTE)
            # or trust the token boundaries of a backslash-escaped quote.
            unsupported = True
        return '""' if text.startswith('"') else " "

    code = SQL_LITERAL.sub(mask, sql)
    if unsupported or any(destructive_ddl(block) for block in blocks):
        return True
    if re.search(r"\bdrop\s+(table|column)\b", code, re.I):
        return True

    pending = set()
    for statement in code.split(";"):
        alter = re.search(ALTER_TABLE + r"(\S+)\s+(.+)", statement, re.I | re.S)
        if not alter:
            continue
        table = alter[1].lower()
        actions = split_fields(alter[2])
        for index, action in enumerate(actions):
            add = ADD_CHECK.fullmatch(action)
            if add:
                pending.discard((table, add[1].lower()))
            if not re.search(r"\bdrop\b", action, re.I):
                continue
            drop = DROP_CONSTRAINT.fullmatch(action)
            if not drop or '"' in table:
                return True
            key = (table, drop[2].lower())
            if key in pending:
                return True
            if len(actions) > 1:
                if drop["optional"] or index + 1 == len(actions):
                    return True
                replacement = ADD_CHECK.fullmatch(actions[index + 1])
                if not replacement or replacement[1].lower() != key[1]:
                    return True
            pending.add(key)
    return bool(pending)


def main():
    if sys.argv[1:2] == ["regenerate"]:
        # Keep the optional writer out of the required gate inventory.
        sys.dont_write_bytecode = True
        import regenerate

        return regenerate.main(ROOT, sys.argv[2:])
    parser = argparse.ArgumentParser(
        description=__doc__, epilog="For API files, see gate_catalog.py regenerate -h."
    )
    parser.add_argument("ids", nargs="*")
    parser.add_argument(
        "--boundary", choices=["crates", "datastore", "retrieval", "migrations"]
    )
    args = parser.parse_args()
    try:
        if args.boundary:
            boundaries(args.boundary)
        else:
            steps = {step["id"]: step for step in load()["steps"]}
            if not args.ids or any(key not in steps for key in args.ids):
                raise ValueError("select known, nonempty gate IDs")
            completed = set()

            def visit(key):
                if key in completed:
                    return
                for dep in steps[key]["depends_on"]:
                    visit(dep)
                execute(steps[key])
                completed.add(key)

            for key in args.ids:
                visit(key)
    except (ValueError, RuntimeError, OSError, subprocess.CalledProcessError) as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
