# SPDX-License-Identifier: Apache-2.0
"""Check the tests unique to either build of munarium-server.

A plain build must list the same tests as an explicit code-mode build.
Each side of the feature boundary must contribute tests, and neither may
ignore those tests. Shared tests are covered by the workspace gate.

The PostgreSQL tests are compiled as ignored without MUNARIUM_TEST_DATABASE_URL,
and some return early without it, so the variable is required.
"""

import os
import subprocess
import sys
from pathlib import Path

SERVER = Path(__file__).resolve().parents[1]
LIST = ["cargo", "test", "--locked", "-p", "munarium-server", "--lib"]


def names(output):
    """The tests in the output of `--list`, which ends with their number."""
    lines = output.splitlines()
    found = {line.removesuffix(": test") for line in lines if line.endswith(": test")}
    if not any(line.startswith(f"{len(found)} test") for line in lines):
        raise ValueError("incomplete or malformed test list")
    return found


def check(label, unique, ignored):
    if not unique:
        raise ValueError(f"no tests unique to {label}")
    left_out = sorted(unique & ignored)
    if left_out:
        raise ValueError(f"ignored tests in {label}: " + ", ".join(left_out))
    return len(unique)


def listed(features, *options, run=subprocess.run):
    command = [*LIST, *features, "--", "--list", *options]
    result = run(command, cwd=SERVER, check=True, stdout=subprocess.PIPE, text=True)
    return names(result.stdout)


def main(environ=os.environ, run=subprocess.run):
    if not environ.get("MUNARIUM_TEST_DATABASE_URL"):
        print("set MUNARIUM_TEST_DATABASE_URL", file=sys.stderr)
        return 1
    feature = ["--features", "code-mode"]
    try:
        disabled = ["--no-default-features"]
        without = listed(disabled, run=run)
        enabled = listed(feature, run=run)
        if listed([], run=run) != enabled:
            raise ValueError("default tests differ from --features code-mode")
        count = check("code-mode", enabled - without, listed(feature, "--ignored", run=run))
        other = check(
            "--no-default-features", without - enabled, listed(disabled, "--ignored", run=run)
        )
    except (ValueError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 1
    print(f"{count} tests only with Code Mode and {other} only without it, none ignored")
    return 0


if __name__ == "__main__":
    sys.exit(main())
