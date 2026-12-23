# SPDX-License-Identifier: Apache-2.0
"""Run one walkthrough against an isolated copy of the shared Compose stack."""

import argparse
import os
import re
import secrets
import shutil
import subprocess
import tomllib
from datetime import UTC, datetime
from pathlib import Path

DEMO = Path(__file__).resolve().parents[1]
REPO = DEMO.parents[1]
TOKEN_NAMES = (
    "DEMO_SERVER_RW",
    "DEMO_SERVER_MGMT",
    "DEMO_MATRIX_RW",
    "DEMO_MATRIX_MGMT",
    "DEMO_SERVER_TOKEN_SECRET",
    "DEMO_SERVER_DB_PASSWORD",
    "DEMO_MATRIX_DB_PASSWORD",
    "DEMO_MATRIX_OWNER_PASSWORD",
    "DEMO_SOURCE_DB_PASSWORD",
    "DEMO_SOURCE_READER_PASSWORD",
)
PORTS = {"SERVER": 0, "LENS": 2, "SOURCE": 4}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("language", choices=("python", "rust"))
    parser.add_argument("action", choices=("test", "stop", "clean"))
    parser.add_argument("project")
    parser.add_argument("port", type=int)
    parser.add_argument("--powershell", action="store_true")
    args = parser.parse_args()
    if not re.fullmatch(r"(?:d01-)?demo-d-[a-z0-9]+(?:-[a-z0-9]+)*", args.project):
        parser.error("Use an isolated demo-d- project name")
    if not 18400 <= args.port <= 18495:
        parser.error("Choose a base port in 18400â€“18495")

    project = (REPO / ".local" / "time-slice-evidence" / args.project).resolve()
    project.relative_to(REPO / ".local" / "time-slice-evidence")
    env_file = project / ".env"
    names = {
        *TOKEN_NAMES,
        "DEMO_FOLDER_ROOT",
        *(f"DEMO_{name}_PORT" for name in PORTS),
    }
    environment = {
        key: value for key, value in os.environ.items() if key.upper() not in names
    }

    def invoke(*command: str, capture: bool = False) -> str:
        return (
            subprocess.run(
                command,
                cwd=DEMO,
                env=environment,
                check=True,
                text=True,
                stdout=subprocess.PIPE if capture else None,
                encoding="utf-8",
            ).stdout
            or ""
        )

    def compose(*command: str, capture: bool = False) -> str:
        files = ["-f", "compose.yaml", "-f", "python/compose.yaml"]
        if args.language == "rust":
            files.extend(("-f", "rust/compose.yaml"))
        return invoke(
            "docker",
            "compose",
            "--env-file",
            str(env_file),
            "-p",
            args.project,
            *files,
            *command,
            capture=capture,
        )

    endpoint = invoke(
        "docker",
        "context",
        "inspect",
        "--format",
        "{{.Endpoints.docker.Host}}",
        capture=True,
    ).strip()
    if not endpoint.startswith(("npipe://", "unix://")):
        raise SystemExit("Select a local Docker context")
    if (
        invoke("docker", "info", "--format", "{{.OSType}}", capture=True).strip()
        != "linux"
    ):
        raise SystemExit("Use Linux containers")
    if args.action in {"stop", "clean"}:
        if (
            not env_file.is_file()
            or (project / "language").read_text().strip() != args.language
        ):
            raise SystemExit("No matching project created by this walkthrough")
        compose(
            "down",
            "--remove-orphans",
            *(("--volumes",) if args.action == "clean" else ()),
        )
        return
    profile_name = os.environ.get("DEMO_PROFILE", "default")
    with Path(__file__).with_name("fixture-profiles.toml").open("rb") as file:
        profile = tomllib.load(file).get(profile_name)
    if profile is None:
        raise SystemExit(
            f"Unknown time-slice evidence fixture profile {profile_name!r}"
        )

    if args.powershell:
        invoke(
            "pwsh",
            "-NoProfile",
            "-File",
            str(REPO / "tools/demo_preflight.ps1"),
            "-Demo",
            "time-slice-evidence",
            "-Profile",
            profile_name,
        )
    else:
        invoke(
            "sh",
            str(REPO / "tools/demo_preflight.sh"),
            "time-slice-evidence",
            profile_name,
        )

    existing = invoke(
        "docker",
        "ps",
        "-aq",
        "--filter",
        f"label=com.docker.compose.project={args.project}",
        capture=True,
    )
    if existing.strip():
        raise SystemExit("Choose a fresh Compose project")
    project.mkdir(parents=True, exist_ok=False)
    shutil.copytree(
        DEMO / profile["initial_policy_folder"], project / "folder/policies"
    )
    (project / "language").write_text(args.language + "\n", encoding="utf-8")
    values = {key: secrets.token_hex(24) for key in TOKEN_NAMES}
    values.update(
        {f"DEMO_{name}_PORT": str(args.port + offset) for name, offset in PORTS.items()}
    )
    values["DEMO_FOLDER_ROOT"] = (project / "folder").as_posix()
    with env_file.open("x", encoding="utf-8") as file:
        for name, value in values.items():
            file.write(f"{name}='{value}'\n")

    report = REPO / "artifacts/time-slice-evidence" / args.project
    report.mkdir(parents=True, exist_ok=False)
    (report / "revision.txt").write_text(
        invoke("git", "rev-parse", "HEAD", capture=True), encoding="utf-8"
    )
    (report / "run.txt").write_text(
        datetime.now(UTC).isoformat() + "\n", encoding="utf-8"
    )
    compose("config", "--quiet")
    compose("up", "-d", "tls-bridge")
    compose("build", "walkthrough")
    gate: tuple[str, ...]
    if args.language == "python":
        for gate in (
            ("ruff", "format", "--check", "."),
            ("ruff", "check", "."),
            ("mypy", "time_slice_demo", "tests"),
            ("pytest", "-q"),
        ):
            compose(
                "run",
                "--rm",
                "--no-deps",
                "--entrypoint",
                "python",
                "walkthrough",
                "-m",
                *gate,
            )
    else:
        for gate in (
            ("fmt", "--check"),
            (
                "clippy",
                "--locked",
                "--offline",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ),
            ("test", "--locked", "--offline"),
        ):
            compose(
                "run",
                "--rm",
                "--no-deps",
                "--entrypoint",
                "cargo",
                "walkthrough",
                *gate,
            )
    compose("up", "-d", "--wait", "--wait-timeout", "180", "server", "matrix", "lens")
    output = compose("run", "--rm", "--no-deps", "walkthrough", capture=True)
    (report / "stdout.txt").write_text(output, encoding="utf-8")
    expected = (
        (DEMO / "CONTRACT.md")
        .read_text(encoding="utf-8")
        .split("```text\n")[1]
        .split("```")[0]
    )
    if output != expected:
        raise SystemExit(
            f"Walkthrough stdout differs from CONTRACT.md. See {report / 'stdout.txt'}"
        )
    print(output, end="")


if __name__ == "__main__":
    main()
