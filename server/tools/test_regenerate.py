# SPDX-License-Identifier: Apache-2.0
"""Fast controls. The separate check_regeneration.py runs the real Rust tools."""

import contextlib
import io
import json
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import regenerate as gen
else:
    import regenerate as gen

ROOT = Path(__file__).resolve().parents[2]


class RegenerationTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        for name in [
            gen.API_SCRIPT,
            gen.MODEL_SCRIPT,
            gen.OPENAPI,
            gen.STUB_SCRIPT,
            gen.PYPROJECT,
            "server/rust-toolchain.toml",
        ]:
            target = self.root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, target)

    def invoke(self, only="api", check=False, expected=0):
        output = io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            status = gen.run(self.root, check, only)
        self.assertEqual(status, expected, output.getvalue())
        return output.getvalue()

    def test_inventory(self):
        stubs = subprocess.check_output(
            ["git", "ls-files", gen.STUBS], cwd=ROOT, text=True
        ).splitlines()
        self.assertEqual(set(stubs), set(gen.OUTPUTS["python"]))
        self.assertEqual(36, len(stubs))
        self.assertEqual(51, len({p for group in gen.OUTPUTS.values() for p in group}))

    def test_blocking_and_async_rust_operations_match(self):
        sdk = ROOT / "clients/rust/munarium-client/src/server_api_generated.rs"
        cli = ROOT / "server/src/munarium-cli/src/server_api_generated.rs"
        calls = re.findall(
            r"pub async fn (\w+)\([^\n]+\n +self\.(?:call|stream)\((.+), request\)",
            sdk.read_text("utf-8"),
        )
        blocking = re.findall(
            r"operation!\((\w+)\([^)]*\), (.+)\);", cli.read_text("utf-8")
        )
        self.assertTrue(calls)
        self.assertEqual(calls, blocking)

    def test_rust_snapshot_includes_literal_build_inputs(self):
        gen.snapshot(ROOT, self.root, ["openapi"])
        # Check direct literals cheaply. The real build also covers macro expansion.
        include = re.compile(r'\binclude_(?:str|bytes)!\s*\(\s*"([^"]+)"')
        missing = set()
        for source in (self.root / "server/src").glob("*/src/**/*.rs"):
            for name in include.findall(source.read_text("utf-8")):
                path = (source.parent / name).resolve()
                relative = path.relative_to(self.root.resolve()).as_posix()
                if not path.is_file():
                    missing.add(relative)
        # These references occur only in tests, which regeneration does not build.
        test_only = {
            "docs/benchmark/multi-collection/expected.json",
            "docs/benchmark/multi-collection/input.json",
            "server/docs/api/capabilities.md",
            "server/docs/guides/server-1.7.md",
            "server/telemetry-profile.json",
            "server/tests/fixtures/matrix-management/refusal.json",
            "server/tests/fixtures/matrix-management/version.json",
            "server/tests/fixtures/matrix-management/whoami.json",
        }
        self.assertFalse(missing - test_only, missing - test_only)

    def test_real_api_generator_selection_and_missing_outputs(self):
        report = self.invoke(check=True, expected=1)
        for name in gen.OUTPUTS["api"]:
            self.assertIn(name, report)
            self.assertFalse((self.root / name).exists())
        self.invoke()
        for name in gen.OUTPUTS["api"]:
            self.assertEqual(
                (self.root / name).read_bytes(), (ROOT / name).read_bytes()
            )
        report = self.invoke(check=True)
        self.assertIn("grpc dependent", report)
        self.assertNotIn("openapi", report)

    def test_later_steps(self):
        expected = {
            "openapi": [
                "api dependent",
                "models dependent",
                "grpc dependent",
                "python dependent",
                "settings independent",
            ],
            "api": [
                "models independent",
                "grpc dependent",
                "python dependent",
                "settings independent",
            ],
            "models": ["grpc independent", "python independent", "settings independent"],
            "grpc": ["python independent", "settings independent"],
            "python": ["settings independent"],
            "settings": ["none"],
        }

        def generate(work, step, binaries):
            for name in gen.OUTPUTS[step]:
                (work / name).parent.mkdir(parents=True, exist_ok=True)
                (work / name).write_bytes(b"example")

        with (
            patch.object(gen, "preflight", return_value={}),
            patch.object(gen, "snapshot"),
            patch.object(gen, "generate", side_effect=generate),
        ):
            for only, lines in expected.items():
                with self.subTest(only=only):
                    report = self.invoke(only, check=True, expected=1)
                    self.assertEqual(
                        [
                            line
                            for line in report.splitlines()
                            if line.endswith(("dependent", "none"))
                        ],
                        lines,
                    )

    def test_models_are_pinned_and_regenerated_from_the_schema(self):
        self.invoke("models")
        self.invoke("models", check=True)
        for name in gen.OUTPUTS["models"]:
            data = (self.root / name).read_bytes()
            self.assertNotIn(b"\r", data)
            self.assertIn(b"ClaimDto", data)
            (self.root / name).write_bytes(b"stale")
            self.assertIn(name, self.invoke("models", check=True, expected=1))
            self.invoke("models")
            self.assertEqual(data, (self.root / name).read_bytes())
        schema = self.root / gen.OPENAPI
        document = json.loads(schema.read_text("utf-8"))
        claim = document["components"]["schemas"]["ClaimDto"]
        claim["properties"]["future_count"] = {"type": "integer", "minimum": 0, "format": "int32"}
        schema.write_text(json.dumps(document), encoding="utf-8")
        report = self.invoke("models", check=True, expected=1)
        for name in gen.OUTPUTS["models"]:
            self.assertIn(f"stale: {name}", report)
        self.invoke("models")
        for name in gen.OUTPUTS["models"]:
            self.assertIn("future_count", (self.root / name).read_text("utf-8"))
        (self.root / gen.MODEL_SCRIPT).write_text("raise SystemExit(0)")
        self.assertIn(gen.MODEL_SCRIPT, self.invoke("models", expected=1))

    def test_crlf_only_does_not_rewrite(self):
        self.invoke()
        file = self.root / gen.PROTO
        crlf = file.read_bytes().replace(b"\n", b"\r\n")
        file.write_bytes(crlf)
        self.invoke(check=True)
        self.invoke()
        self.assertEqual(crlf, file.read_bytes())

    def test_changed_generator_refused_before_generation(self):
        (self.root / gen.API_SCRIPT).write_text("raise SystemExit(0)")
        with patch.object(gen, "generate") as generate:
            report = self.invoke(expected=1)
        generate.assert_not_called()
        self.assertIn(gen.API_SCRIPT, report)
        self.assertIn("expected", report)
        self.assertNotIn("not checked", report)

    def test_wrong_or_missing_python_tool(self):
        for version in ("0.0", gen.metadata.PackageNotFoundError("grpcio-tools")):
            with (
                self.subTest(version=version),
                patch.object(gen.metadata, "version", side_effect=[version]),
                patch.object(gen, "generate") as generate,
            ):
                report = self.invoke("python", check=True, expected=1)
                generate.assert_not_called()
                self.assertIn("grpcio-tools", report)
                self.assertIn(
                    "not checked" if isinstance(version, Exception) else "found 0.0",
                    report,
                )
                if isinstance(version, str):
                    self.assertNotIn("not checked", report)
                    self.assertIn("expected 1.83.1", report)
                self.assertNotIn("current", report)

    def test_middle_failure_discards_partial_output(self):
        def fail(root, step, binaries):
            if step == "openapi":
                (root / gen.OPENAPI).parent.mkdir(parents=True, exist_ok=True)
                (root / gen.OPENAPI).write_bytes(b"new schema")
                return
            self.assertEqual(step, "api")
            (root / gen.PROTO).parent.mkdir(parents=True, exist_ok=True)
            (root / gen.PROTO).write_bytes(b"partial")
            raise subprocess.CalledProcessError(1, "generator")

        self.invoke()
        with (
            patch.object(gen, "preflight", return_value={}),
            patch.object(gen, "snapshot"),
            patch.object(gen, "generate", side_effect=fail),
        ):
            report = self.invoke(None, expected=1)
        self.assertTrue(report.startswith("api:"), report)
        self.assertEqual(
            (self.root / gen.OPENAPI).read_bytes(), (ROOT / gen.OPENAPI).read_bytes()
        )
        self.invoke(check=True)

    def test_check_refuses_a_temporary_directory_in_the_checkout(self):
        with patch.object(tempfile, "tempdir", str(self.root)):
            report = self.invoke(check=True, expected=1)
            self.assertIn("outside", report)

    def test_malformed_version_is_a_preflight_failure(self):
        with patch.object(subprocess, "check_output", return_value="unknown"):
            self.assertIn("cargo", self.invoke("openapi", expected=1))

    def test_missing_stub_tool_still_checks_independent_steps(self):
        seen = []

        def generate(work, step, binaries):
            seen.append(step)
            for name in gen.OUTPUTS[step]:
                (work / name).parent.mkdir(parents=True, exist_ok=True)
                (work / name).write_bytes(b"generated")

        with (
            patch.object(
                gen.metadata, "version", side_effect=gen.metadata.PackageNotFoundError
            ),
            patch.object(subprocess, "check_output", return_value="tool 1.100.1"),
            patch.object(gen, "snapshot"),
            patch.object(gen, "generate", side_effect=generate),
        ):
            self.invoke(None, expected=1)
            self.assertFalse(seen)
            report = self.invoke(None, check=True, expected=1)
        self.assertEqual(seen, ["openapi", "api", "models", "grpc", "settings"])
        self.assertIn("python: not checked", report)
        self.assertIn("stale: server/docs/api/openapi.json", report)

    def test_rust_version_and_missing_cargo(self):
        with (
            patch.object(subprocess, "check_output", return_value="cargo 0.0"),
            patch.object(gen, "snapshot") as snapshot,
        ):
            self.assertIn(
                "cargo: expected 1.100.1, found 0.0", self.invoke("openapi", expected=1)
            )
            snapshot.assert_not_called()
        with patch.object(subprocess, "check_output", side_effect=FileNotFoundError):
            report = self.invoke(None, check=True, expected=1)
            for step in gen.OUTPUTS:
                self.assertIn(f"{step}: not checked", report)

    def test_missing_script_does_not_block_settings(self):
        (self.root / gen.API_SCRIPT).unlink()
        with patch.object(subprocess, "check_output", return_value="tool 1.100.1"):
            missing = gen.preflight(self.root, list(gen.OUTPUTS))
        self.assertEqual(set(missing), {"api", "grpc", "python"})

    def test_publication_failure_restores_originals(self):
        self.invoke()
        first, second = [self.root / p for p in gen.OUTPUTS["api"][:2]]
        first.write_bytes(b"original\r\n")
        second.write_bytes(b"second")
        replace = Path.replace

        def fail_once(path, target):
            if target == second:
                raise OSError("busy")
            return replace(path, target)

        with patch.object(Path, "replace", fail_once):
            self.assertIn("api", self.invoke(expected=1))
        self.assertEqual(first.read_bytes(), b"original\r\n")
        self.assertEqual(second.read_bytes(), b"second")

    def test_cli_rejects_combining_regeneration_and_a_gate(self):
        result = subprocess.run(
            [sys.executable, "server/tools/gate_catalog.py", "regenerate", "format"],
            cwd=ROOT,
            capture_output=True,
            check=False,
        )
        self.assertEqual(2, result.returncode)


if __name__ == "__main__":
    unittest.main()
