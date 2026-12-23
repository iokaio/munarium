# SPDX-License-Identifier: Apache-2.0
"""Start and remove an isolated Compose stack for the time-slice demo."""

import argparse
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys


DEMO = Path(__file__).resolve().parent
STATE_ROOT = DEMO.parents[1] / ".local" / "time-slice-evidence"
PORTS = {"SERVER": 0, "LENS": 2, "SOURCE": 4}
CREDENTIALS = (
    "SERVER_RW", "SERVER_MGMT", "MATRIX_RW", "MATRIX_MGMT", "SERVER_TOKEN_SECRET",
    "SERVER_DB_PASSWORD", "MATRIX_DB_PASSWORD", "MATRIX_OWNER_PASSWORD",
    "SOURCE_DB_PASSWORD", "SOURCE_READER_PASSWORD",
)


def run(*command: str, capture: bool = False) -> str:
    completed = subprocess.run(command, cwd=DEMO, check=True, text=True,
                               stdout=subprocess.PIPE if capture else None)
    return completed.stdout.strip() if capture else ""


def setup(state: Path, base_port: int) -> dict[str, str]:
    dotenv = state / ".env"
    if not dotenv.exists():
        state.mkdir(parents=True, exist_ok=True)
        shutil.copytree(DEMO / "fixtures/folder/initial", state / "folder/policies")
        settings = {f"DEMO_{key}": secrets.token_hex(24) for key in CREDENTIALS}
        settings.update({
            f"DEMO_{name}_PORT": str(base_port + offset)
            for name, offset in PORTS.items()
        })
        folder = Path("..", "..", ".local", "time-slice-evidence", state.name, "folder")
        settings["DEMO_FOLDER_ROOT"] = folder.as_posix()
        fd = os.open(dotenv, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            handle.writelines(f"{key}={value}\n" for key, value in settings.items())
    return dict(line.split("=", 1) for line in dotenv.read_text(encoding="utf-8").splitlines())


def test_dotnet(state: Path, settings: dict[str, str], compose: tuple[str, ...]) -> None:
    environment = os.environ | settings | {
        "MSBUILDDISABLENODEREUSE": "1",
        "UseSharedCompilation": "false",
    }
    for override in ("DEMO_SERVER_URL", "DEMO_MATRIX_URL", "DEMO_DYNAMO_URL", "DEMO_SOURCE_HOST"):
        environment.pop(override, None)
    dotnet = DEMO / "dotnet"
    tests = "tests/TimeSliceEvidence.Tests.csproj"
    build_switches = ("-m:1", "-nodeReuse:false", "-p:UseSharedCompilation=false")
    reports = DEMO.parents[1] / "artifacts" / DEMO.name / state.name
    reports.mkdir(parents=True, exist_ok=True)
    try:
        for args in (
            ("restore", tests, "--locked-mode", *build_switches),
            ("build", tests, "-c", "Release", "--no-restore", "-warnaserror", *build_switches),
            ("test", tests, "-c", "Release", "--no-build", *build_switches),
        ):
            subprocess.run(("dotnet", *args), cwd=dotnet, env=environment, check=True)
        run(*compose, "up", "-d", "--wait", "--wait-timeout", "180")
        run(*compose, "build", "dotnet")
        with (reports / "dotnet.txt").open("w", encoding="utf-8") as output:
            subprocess.run((*compose, "run", "--rm", "--no-deps", "-T", "dotnet"),
                           cwd=DEMO, stdout=output, check=True)
        actual = (reports / "dotnet.txt").read_text(encoding="utf-8")
        expected = (DEMO / "CONTRACT.md").read_text(encoding="utf-8").split("```text\n")[1].split("```")[0]
        sys.stdout.write(actual)
        if actual != expected:
            raise SystemExit(f"Output differed from CONTRACT.md. See {reports / 'dotnet.txt'}")
    finally:
        subprocess.run(("dotnet", "build-server", "shutdown"), cwd=dotnet, env=environment, check=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("up", "test", "down", "clean"))
    parser.add_argument("project")
    parser.add_argument("base_port", type=int)
    args = parser.parse_args()
    project = re.fullmatch(r"(?:d01-)?demo-([cd])-[a-z0-9-]+", args.project)
    if project is None:
        parser.error("Use a unique demo-c- or demo-d- project name.")
    first_port = {"c": 18300, "d": 18400}[project[1]]
    if not first_port <= args.base_port <= first_port + 99 - max(PORTS.values()):
        parser.error(f"Choose a base port from {first_port} through {first_port + 95}.")
    endpoint = run("docker", "context", "inspect", "--format",
                   "{{.Endpoints.docker.Host}}", capture=True)
    if not endpoint.startswith(("npipe://", "unix://")):
        parser.error("Select a local Docker context.")
    if run("docker", "info", "--format", "{{.OSType}}", capture=True) != "linux":
        parser.error("Use Linux containers.")

    state = STATE_ROOT / args.project
    dotenv = state / ".env"
    compose = ("docker", "compose", "--env-file", str(dotenv), "-p", args.project, "-f", "compose.yaml")
    if args.action in ("down", "clean"):
        if dotenv.is_file():
            run(*compose, "down", *(("--volumes",) if args.action == "clean" else ()))
        return
    if args.action == "test" and dotenv.exists():
        parser.error("Use a fresh project name for the test workflow.")

    settings = setup(state, args.base_port)
    current_ports = [int(settings[f"DEMO_{name}_PORT"]) for name in PORTS]
    if current_ports != [args.base_port + offset for offset in PORTS.values()]:
        parser.error("Use this project's original base port.")
    if any(key in os.environ for key in settings):
        parser.error("Unset exported DEMO settings before running the wrapper.")
    run(*compose, "config", "--quiet")
    if args.action == "test":
        test_dotnet(state, settings, compose)
    else:
        run(*compose, "up", "-d", "--wait", "--wait-timeout", "180")


if __name__ == "__main__":
    main()
