# SPDX-License-Identifier: Apache-2.0
"""Exercise real regeneration in a disposable copy. Run after a clean --check."""

import argparse
import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import regenerate as gen

ROOT = Path(__file__).resolve().parents[2]
FILES = {path for group in gen.OUTPUTS.values() for path in group}
SERVER = "server/src/munarium-server/src/"
GRPC = "server/docs/api/grpc-reference.md"
STUB = gen.STUBS + "/mmp/v1/"
CASES = {
    "endpoint": (
        SERVER + "rest.rs",
        'path = "/healthz"',
        'path = "/healthz/example"',
        {gen.OPENAPI, *gen.OUTPUTS["api"], GRPC, STUB + "server_api_pb2_grpc.py"},
    ),
    "field": (
        "server/proto/mmp/v1/common.proto",
        "string tenant_id = 1;",
        "string tenant_id = 1;\n  string example = 2;",
        {GRPC, STUB + "common_pb2.py", STUB + "common_pb2.pyi"},
    ),
    "setting": (
        SERVER + "settings/catalog.rs",
        "Selects the PostgreSQL or in-memory ledger store.",
        "Choose a ledger store.",
        {"server/docs/reference/settings.md"},
    ),
}


def fingerprints(root):
    return {
        p.relative_to(root).as_posix(): hashlib.sha256(p.read_bytes()).digest()
        for p in root.rglob("*")
        if p.is_file()
    }


def exercise(case):
    with tempfile.TemporaryDirectory(prefix="api-test-") as directory:
        root = Path(directory)
        # Read the checkout's tracked names and HEAD without creating another
        # repository or touching the index. All working bytes are private.
        git_dir = subprocess.check_output(
            ["git", "rev-parse", "--absolute-git-dir"], cwd=ROOT, text=True
        ).strip()
        env = dict(
            os.environ, GIT_DIR=git_dir, GIT_WORK_TREE=str(root), GIT_OPTIONAL_LOCKS="0"
        )
        gen.snapshot(ROOT, root, gen.OUTPUTS)
        for name in FILES | {
            gen.PYPROJECT,
            "server/tools/gate_catalog.py",
            "server/tools/regenerate.py",
        }:
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, root / name)
        command = [sys.executable, "server/tools/gate_catalog.py", "regenerate"]
        if case == "drift":
            for name in FILES:
                path = root / name
                path.write_bytes(b"!" + path.read_bytes()[1:])
            command.append("--check")
            expected = FILES
        else:
            name, old, new, expected = CASES[case]
            source = root / name
            text = source.read_text("utf-8")
            if text.count(old) != 1:
                raise ValueError(f"update {case} fixture for {name}")
            source.write_text(text.replace(old, new), encoding="utf-8", newline="\n")
        before = fingerprints(root)
        result = subprocess.run(
            command, cwd=root, env=env, stdout=subprocess.PIPE, text=True, check=False
        )
        print(result.stdout, end="")
        after = fingerprints(root)
        changed = {
            p for p in before.keys() | after.keys() if before.get(p) != after.get(p)
        }
        prefix = "stale: " if case == "drift" else "updated: "
        named = {
            line[len(prefix) :]
            for line in result.stdout.splitlines()
            if line.startswith(prefix)
        }
        writes = set() if case == "drift" else expected
        if (
            result.returncode != int(case == "drift")
            or named != expected
            or changed != writes
        ):
            raise RuntimeError(
                f"{case}: exit {result.returncode}, unexpected or missing names {named ^ expected}, "
                f"unexpected or missing changes {changed ^ writes}"
            )
        print(f"{case}: {len(named)} named, {len(changed)} changed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=["drift", *CASES])
    selected = parser.parse_args().case
    for case in [selected] if selected else ["drift", *CASES]:
        exercise(case)
