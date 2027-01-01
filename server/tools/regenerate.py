# SPDX-License-Identifier: Apache-2.0
"""Regenerate tracked Server API files in dependency order, or check for drift."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
from importlib import metadata
from pathlib import Path

OPENAPI = "server/docs/api/openapi.json"
PROTO = "server/proto/mmp/v1/server_api.proto"
BRIDGE = "server/src/munarium-server/src/grpc_api_generated.rs"
STUBS = "clients/python/src/munarium_client/_proto"
API_SCRIPT = "scripts/generate_server_api.py"
MODEL_SCRIPT = "scripts/generate_client_models.py"
STUB_SCRIPT = "clients/python/scripts/gen_protos.py"
PYPROJECT = "clients/python/pyproject.toml"
# These generators have no release numbers. Review their outputs and update the
# corresponding LF SHA-256 when changing a script.
SCRIPTS = {
    "api": (
        API_SCRIPT,
        "018581353181a9ecd4c77378989cc4cfb8ec65f03606215e535e36e54e004bba",
    ),
    "models": (
        MODEL_SCRIPT,
        "50ccda2124b7a7680e87ef5bb6650f624254bfedc48d890d13bf48dc793e3561",
    ),
    "python": (
        STUB_SCRIPT,
        "6c0ea64aa6e0cb74c5cc7a9fba00fd30483b7923919257b380f647133bfd0107",
    ),
}
MESSAGES = "admin command common ingest ledger provider query retrieval runbook server_api session"
OUTPUTS = {
    "openapi": [OPENAPI],
    "api": [
        PROTO,
        BRIDGE,
        "clients/server-api.json",
        "clients/python/src/munarium_client/server_api.py",
        "server/src/munarium-cli/src/server_api_generated.rs",
        "clients/rust/munarium-client/src/server_api_generated.rs",
        "clients/dotnet/src/Ioka.Munarium.Client/ServerApiClient.Generated.cs",
        "clients/java/src/main/java/io/ioka/munarium/client/ServerApiClient.java",
    ],
    "models": [
        "clients/python/src/munarium_client/models_generated.py",
        "clients/rust/munarium-client/src/models_generated.rs",
        "clients/dotnet/src/Ioka.Munarium.Client/Models.Generated.cs",
        "clients/java/src/main/java/io/ioka/munarium/client/model/OpenApiModels.java",
    ],
    "grpc": ["server/docs/api/grpc-reference.md"],
    "python": [f"{STUBS}/{package}__init__.py" for package in ("", "mmp/", "mmp/v1/")]
    + [
        f"{STUBS}/mmp/v1/{name}{suffix}"
        for name in MESSAGES.split()
        for suffix in ("_pb2.py", "_pb2.pyi", "_pb2_grpc.py")
    ],
    "settings": ["server/docs/reference/settings.md"],
}
REMAINING = {
    "openapi": ("api", "models", "grpc", "python"),
    "api": ("grpc", "python"),
}
RUST = {"openapi", "grpc", "settings"}


def lf(data):
    return data.replace(b"\r\n", b"\n")


def require(name, actual, pinned):
    if actual != pinned:
        raise ValueError(f"{name}: expected {pinned}, found {actual}")


def preflight(root, steps):
    missing = {}
    for step, (name, pin) in SCRIPTS.items():
        if step in steps:
            if not (root / name).is_file():
                missing[step] = name
            else:
                require(
                    name,
                    hashlib.sha256(lf((root / name).read_bytes())).hexdigest(),
                    pin,
                )
    if "python" in steps:
        project = tomllib.loads((root / PYPROJECT).read_text("utf-8"))["project"]
        dev = project["optional-dependencies"]["dev"]
        pins = [
            s.removeprefix("grpcio-tools==")
            for s in dev
            if s.startswith("grpcio-tools==")
        ]
        if len(pins) != 1 or not pins[0]:
            raise ValueError(f"{PYPROJECT}: expected one exact grpcio-tools pin")
        try:
            require("grpcio-tools", metadata.version("grpcio-tools"), pins[0])
        except metadata.PackageNotFoundError:
            missing["python"] = "grpcio-tools"
    if RUST.intersection(steps):
        server = root / "server"
        config = tomllib.loads((server / "rust-toolchain.toml").read_text("utf-8"))
        for tool in ("cargo", "rustc"):
            try:
                version = subprocess.check_output([tool, "-V"], cwd=server, text=True)
            except (FileNotFoundError, subprocess.CalledProcessError):
                missing.update({s: tool for s in steps if s in RUST})
                break
            parts = version.split()
            if len(parts) < 2:
                raise ValueError(f"{tool}: cannot read installed version")
            require(tool, parts[1], config["toolchain"]["channel"])
    for step in steps:
        if step in missing:
            for dependent in REMAINING.get(step, ()):
                if dependent in steps:
                    missing.setdefault(dependent, step)
    return missing


def snapshot(root, work, steps):
    """Copy working bytes. Never bring ignored release protos or local state."""
    names = set()
    if RUST.intersection(steps):
        names.update(
            subprocess.check_output(
                [
                    "git",
                    "ls-files",
                    "-z",
                    "--",
                    "server/Cargo.*",
                    "server/rust-toolchain.toml",
                    "server/src",
                    "server/conformance",
                    "server/runbooks",
                    "server/proto",
                    "server/contract",
                    "server/docs/api/errors.md",
                    "server/docs/guides/console-proxy-sign-on.md",
                    "server/docs/log-events.md",
                    "server/docs/ops/quota-routes.tsv",
                ],
                cwd=root,
            )
            .decode()
            .rstrip("\0")
            .split("\0")
        )
    elif "python" in steps:
        names.update(f"server/proto/mmp/v1/{name}.proto" for name in MESSAGES.split())
    if ("api" in steps or "models" in steps) and "openapi" not in steps:
        names.add(OPENAPI)
    names.update(SCRIPTS[s][0] for s in steps if s in SCRIPTS)
    # The Server cannot compile without its own generated bridge and proto.
    # Bootstrap those two inputs from HEAD, even if local outputs are broken.
    # The api step replaces both before either proto consumer runs.
    names.discard(BRIDGE)
    if "openapi" in steps or "settings" in steps:
        for name in (BRIDGE, PROTO):
            names.discard(name)
            path = work / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(
                subprocess.check_output(["git", "show", f"HEAD:{name}"], cwd=root)
            )
    for name in names:
        target = work / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(root / name, target)
    for step in steps:
        for name in OUTPUTS[step]:
            (work / name).parent.mkdir(parents=True, exist_ok=True)


def build(work, package, binary):
    # Keep build files out of the checkout even when the caller normally
    # builds into server/target. An external target directory can be reused.
    env = os.environ.copy()
    env.pop("CARGO_BUILD_BUILD_DIR", None)
    target = env.get("CARGO_TARGET_DIR")
    if (
        not target
        or not Path(target).is_absolute()
        or Path(target).resolve().is_relative_to(Path(__file__).resolve().parents[2])
    ):
        env["CARGO_TARGET_DIR"] = str(work / "target")
    messages = subprocess.check_output(
        [
            "cargo",
            "build",
            "--locked",
            "-q",
            "-p",
            package,
            "--bin",
            binary,
            "--message-format=json-render-diagnostics",
        ],
        cwd=work / "server",
        env=env,
    )
    for line in messages.splitlines():
        message = json.loads(line)
        if message.get("executable") and message["target"]["name"] == binary:
            return message["executable"]
    raise ValueError(f"cargo did not supply {binary}")


def generate(work, step, binaries):
    for name in OUTPUTS[step]:
        (work / name).unlink(missing_ok=True)
    if step in SCRIPTS:
        subprocess.run(
            [sys.executable, "-B", SCRIPTS[step][0]],
            cwd=work,
            check=True,
            stdout=subprocess.DEVNULL,
        )
        return
    if step == "grpc":
        cmd = [build(work, "munarium-proto", "gen-grpc-docs")]
    else:
        # Use the same Server executable for settings after the proto changes.
        if "server" not in binaries:
            binaries["server"] = build(work, "munarium-server", "munarium-server")
        cmd = [
            binaries["server"],
            "openapi" if step == "openapi" else "settings-reference",
        ]
    data = subprocess.check_output(cmd, cwd=work / "server")
    if not data:
        raise ValueError("generator produced no output")
    (work / OUTPUTS[step][0]).write_bytes(lf(data))


def replace(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as output:
            temporary = Path(output.name)
            output.write(data)
        if path.exists():
            shutil.copymode(path, temporary)
        temporary.replace(path)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def publish(changes):
    written = []
    try:
        for step, path, old, new in changes:
            replace(path, new)
            written.append((path, old))
    except OSError as error:
        for path, old in reversed(written):
            if old is None:
                path.unlink()
            else:
                replace(path, old)
        raise RuntimeError(f"{step}: publication failed: {error}") from error


def run(root, check, only):
    steps = [only] if only else list(OUTPUTS)
    step = "preflight"
    try:
        missing = preflight(root, steps)
        for name, tool in missing.items():
            print(f"{name}: not checked ({tool} unavailable)", file=sys.stderr)
        if missing and not check:
            return 1
        steps = [s for s in steps if s not in missing]
        if not steps:
            return 1
        if Path(tempfile.gettempdir()).resolve().is_relative_to(root):
            raise ValueError("choose a temporary directory outside the checkout")
        changes = []
        step = "snapshot"
        with tempfile.TemporaryDirectory(prefix="api-") as directory:
            work = Path(directory)
            snapshot(root, work, steps)
            binaries = {}
            for step in steps:
                generate(work, step, binaries)
                for name in OUTPUTS[step]:
                    path = root / name
                    if path.resolve() != path:
                        raise ValueError(f"expected an ordinary output path: {name}")
                    new = lf((work / name).read_bytes())
                    old = path.read_bytes() if path.exists() else None
                    if old is None or lf(old) != new:
                        changes.append((step, path, old, new))
        if not check:
            step = "publication"
            publish(changes)
        for _, path, _, _ in changes:
            print("stale:" if check else "updated:", path.relative_to(root).as_posix())
        if only:
            print("remaining:")
            later = list(OUTPUTS)[list(OUTPUTS).index(only) + 1 :]
            for name in later:
                print(
                    name,
                    "dependent" if name in REMAINING.get(only, ()) else "independent",
                )
            if not later:
                print("none")
        print(
            f"{sum(len(OUTPUTS[s]) for s in steps)} files compared, {len(changes)} differences"
        )
        return int(bool(missing or (check and changes)))
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"{step}: {error}", file=sys.stderr)
        return 1


def main(root, argv):
    parser = argparse.ArgumentParser(
        prog="gate_catalog.py regenerate", description=__doc__
    )
    parser.add_argument(
        "--check", action="store_true", help="report differences without writing"
    )
    parser.add_argument("--only", choices=OUTPUTS, help="use existing upstream inputs")
    args = parser.parse_args(argv)
    return run(root, args.check, args.only)
