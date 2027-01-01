# SPDX-License-Identifier: Apache-2.0
"""Check that the Code Mode tests of munarium-server exist and that all of them run.

`cargo test` also succeeds when it has nothing to run or reports a test as
ignored. A Code Mode test here is one that the library lists only with the
feature `code-mode`, so a new one counts without an entry anywhere. The list
without the feature comes from `--no-default-features`. The check therefore
stays valid if `code-mode` becomes a default feature.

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


def check(without, with_feature, ignored):
    code_mode = with_feature - without
    if not code_mode:
        raise ValueError("no Code Mode test found with the feature code-mode")
    left_out = sorted(code_mode & ignored)
    if left_out:
        raise ValueError("ignored Code Mode tests: " + ", ".join(left_out))
    return len(code_mode)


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
        count = check(
            listed(["--no-default-features"], run=run),
            listed(feature, run=run),
            listed(feature, "--ignored", run=run),
        )
    except (ValueError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 1
    print(f"{count} Code Mode tests, none of them ignored")
    return 0


if __name__ == "__main__":
    sys.exit(main())
