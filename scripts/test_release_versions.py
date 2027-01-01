# SPDX-License-Identifier: Apache-2.0
"""Negative controls for source drift and unpublished installation defaults."""

import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from check_release_versions import INSTALL_DOCS, OTHER_PRODUCTS, check

SOURCE = "2.4.0"
PUBLISHED = "2.3.2"


class ReleaseVersionTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.files = {
            "server/Cargo.lock": f'[[package]]\nname = "munarium-server"\nversion = "{SOURCE}"\n',
            "server/Cargo.toml": f'[workspace.package]\nversion = "{SOURCE}"\n',
            "server/release-versions.json": json.dumps(
                {"published_image": PUBLISHED, "prepared_source": SOURCE}
            ),
            "server/Dockerfile": f'ARG BUILD_VERSION="{SOURCE}"\n',
            "server/docs/api/openapi.json": json.dumps({"info": {"version": SOURCE}}),
            "clients/server-api.json": json.dumps({"server_version": SOURCE}),
            "clients/compatibility.json": json.dumps({"target_server": SOURCE}),
            "server/deploy/helm/munarium/Chart.yaml": f'appVersion: "{SOURCE}"\n',
            "server/deploy/helm/munarium/values.yaml": f'image:\n  # published default\n  repository: ""\n  tag: "{PUBLISHED}"\n',
        }
        for path in INSTALL_DOCS:
            self.files[path] = f"docker pull iokaio/munarium:{PUBLISHED}\n"
        self.files["server/CONTAINER.md"] += (
            f"### Last published image: {PUBLISHED}\n"
            f"docker build --tag iokaio/munarium:{SOURCE}-rc.1 .\n"
        )
        self.write()

    def write(self):
        for name, text in self.files.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")

    def test_preparation_keeps_published_defaults(self):
        self.assertEqual(check(self.root, ("server",)), [])

    def test_publication_moves_all_defaults_together(self):
        self.files = {name: text.replace(PUBLISHED, SOURCE) for name, text in self.files.items()}
        self.write()
        self.assertEqual(check(self.root, ("server",)), [])

    def test_each_source_version_drift_fails(self):
        for name in (
            "server/Cargo.toml",
            "server/Dockerfile",
            "server/docs/api/openapi.json",
            "clients/server-api.json",
            "clients/compatibility.json",
            "server/deploy/helm/munarium/Chart.yaml",
        ):
            with self.subTest(path=name):
                original = self.files[name]
                self.files[name] = original.replace(SOURCE, "2.2.0")
                self.write()
                self.assertTrue(check(self.root, ("server",)))
                self.files[name] = original
                self.write()

    def test_each_published_default_drift_fails(self):
        for name in (
            "server/deploy/helm/munarium/values.yaml",
            *INSTALL_DOCS,
        ):
            with self.subTest(path=name):
                original = self.files[name]
                self.files[name] = original.replace(PUBLISHED, SOURCE)
                self.write()
                self.assertTrue(any(name in error for error in check(self.root, ("server",))))
                self.files[name] = original
                self.write()

    def test_client_target_can_precede_source_patch_only(self):
        for target, valid in (("2.3.9", False), ("2.4.1", False), ("2.4.0", True)):
            with self.subTest(target=target):
                self.files["clients/compatibility.json"] = json.dumps({"target_server": target})
                self.write()
                self.assertEqual(not check(self.root, ("server",)), valid)
        self.files["server/Cargo.toml"] = self.files["server/Cargo.toml"].replace(SOURCE, "2.4.1")
        for name in (
            "server/Cargo.lock",
            "server/release-versions.json",
            "server/Dockerfile",
            "server/docs/api/openapi.json",
            "clients/server-api.json",
            "server/deploy/helm/munarium/Chart.yaml",
        ):
            self.files[name] = self.files[name].replace(SOURCE, "2.4.1")
        self.files["clients/compatibility.json"] = json.dumps({"target_server": "2.4.0"})
        self.write()
        self.assertEqual(check(self.root, ("server",)), [])

    def test_prepared_source_mismatch_fails(self):
        self.files["server/release-versions.json"] = json.dumps(
            {"published_image": PUBLISHED, "prepared_source": PUBLISHED}
        )
        self.write()
        self.assertTrue(any("prepared_source" in error for error in check(self.root, ("server",))))

    def test_helm_pin_is_checked(self):
        self.files["server/deploy/helm/munarium/README.md"] = (
            f"helm install --set image.tag={SOURCE}\n"
        )
        self.write()
        self.assertTrue(any("README.md" in error for error in check(self.root, ("server",))))

    def test_other_products_are_known_by_file_name_and_version(self):
        for path, text in OTHER_PRODUCTS:
            with self.subTest(path=path, text=text):
                found = next(v for v in ("0.19.0", "2.8.6", "52.0.1") if v in text)
                self.files[path] = f"uses {text}.\n"
                self.write()
                self.assertEqual(check(self.root, ("server",)), [])
                for line in (
                    f"Current Server version 9.9.9 with {text}",  # a wrong Munarium version beside it
                    text.replace(found, "9.9.9"),  # another version of the same product
                    f"Munarium {found}",  # the same version under another name
                ):
                    self.files[path] = f"{line}\n"
                    self.write()
                    errors = check(self.root, ("server",))
                    self.assertEqual(len(errors), 1, (line, errors))
                    self.assertIn(f"{path}:1:", errors[0])
                # The same words in another file are not known either.
                self.files[path] = ""
                self.files["server/compute/notes.md"] = f"{text}\n"
                self.write()
                errors = check(self.root, ("server",))
                self.assertEqual(len(errors), 1, errors)
                self.assertIn("server/compute/notes.md:1:", errors[0])
                del self.files["server/compute/notes.md"]
                (self.root / "server/compute/notes.md").unlink()

    def test_unpublished_or_mutable_install_tag_fails(self):
        for tag in (f"{SOURCE}-rc.1", "latest", "2.4"):
            with self.subTest(tag=tag):
                self.files["README.md"] = f"docker pull iokaio/munarium:{tag}\n"
                self.write()
                self.assertTrue(
                    any("README.md" in error for error in check(self.root, ("server",)))
                )

    def test_missing_or_duplicate_declarations_fail(self):
        for value in ("", f'ARG BUILD_VERSION="{SOURCE}"\n' * 2):
            with self.subTest(value=value):
                self.files["server/Dockerfile"] = value
                self.write()
                self.assertTrue(
                    any("Dockerfile" in error for error in check(self.root, ("server",)))
                )

    def test_missing_input_fails(self):
        (self.root / "server/release-versions.json").unlink()
        self.assertTrue(check(self.root, ("server",)))

    def test_malformed_version_fails(self):
        for version in ("latest", "2.4", "2.4.0-rc.1", 123):
            with self.subTest(version=version):
                self.files["server/release-versions.json"] = json.dumps(
                    {"published_image": version, "prepared_source": SOURCE}
                )
                self.write()
                self.assertTrue(check(self.root, ("server",)))

    def test_published_version_cannot_exceed_source(self):
        self.files = {name: text.replace(PUBLISHED, "3.0.0") for name, text in self.files.items()}
        self.write()
        self.assertIn(
            "server/release-versions.json: published image is newer than source",
            check(self.root, ("server",)),
        )


class ProductTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.source = self.root / "lens/release-versions.json"
        self.source.parent.mkdir()
        self.source.write_text(
            json.dumps({"prepared_source": SOURCE, "published_image": PUBLISHED})
        )
        (self.root / "lens/Cargo.toml").write_text(f'[package]\nversion = "{SOURCE}"\n')
        (self.root / "lens/Cargo.lock").write_text(
            f'[[package]]\nname = "munarium-lens"\nversion = "{SOURCE}"\n'
        )

    def run_cli(self, *args):
        result = subprocess.run(
            [
                sys.executable,
                str(Path(__file__).with_name("check_release_versions.py")),
                "--root",
                str(self.root),
                "--product",
                "lens",
                *args,
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotIn("Traceback", result.stderr)
        return result.returncode, result.stdout + result.stderr

    def test_local_check_discovers_new_mentions_and_reports_every_location(self):
        self.assertEqual(self.run_cli()[0], 0)
        (self.root / "lens/new.md").write_text(
            "Current Lens version 5.6.7\nimage: iokaio/munarium-lens:5.6.8-cuda\nUnknown 5.6.9\n"
        )
        code, output = self.run_cli()
        self.assertEqual(code, 1)
        for n, value, expected in [
            (1, "5.6.7", SOURCE),
            (2, "5.6.8", PUBLISHED),
            (3, "5.6.9", "classification"),
        ]:
            self.assertRegex(output, rf"lens/new.md:{n}.*{expected}.*{value}")

    def test_dry_run_write_and_owner_boundaries(self):
        for path in (
            "CHANGELOG.md",
            "contract/x.md",
            "src/migrations/a.sql",
            "tests/example.md",
            "generated.py",
            "Cargo.lock",
        ):
            target = self.root / "lens" / path
            target.parent.mkdir(parents=True, exist_ok=True)
            if not target.exists():
                target.write_text(f"# @generated\nCurrent Lens version {SOURCE}\n")
        doc = self.root / "lens/README.md"
        doc.write_bytes(
            f"Current Lens version {SOURCE}\r\nFrom Lens {SOURCE} TLS is enabled.\r\n"
            f"docker pull iokaio/munarium-lens:{PUBLISHED}-cuda\r\n".encode()
        )
        paths = [p for p in self.root.rglob("*") if p.is_file()]
        before = {p: p.read_bytes() for p in paths}
        args = ("--prepare", "lens=2.4.1")
        code, output = self.run_cli(*args, "--dry-run")
        self.assertEqual(code, 0, output)
        self.assertIn("cargo", output)
        self.assertEqual(before, {p: p.read_bytes() for p in paths})
        code, output = self.run_cli(*args, "--write")
        self.assertIn("cargo", output)
        self.assertEqual(doc.read_bytes(), before[doc].replace(b"2.4.0", b"2.4.1", 1))
        for p in paths:
            if p not in (self.source, doc, self.root / "lens/Cargo.toml"):
                self.assertEqual(p.read_bytes(), before[p], p)
        self.assertIn("lens/Cargo.lock", self.run_cli()[1])

    def test_generated_history_and_pinned_examples_are_never_rewritten(self):
        inputs = {
            "src/build.generated.py": f'VERSION = "Current Lens version {SOURCE}"\n',
            "generated/example.txt": f"Current Lens version {SOURCE}\n",
            "docs/history/release.md": f"Current Lens version {SOURCE}\n",
            "README.md": f"Previously published on 2022-03-14: iokaio/munarium-lens:{SOURCE}\n",
            "CHANGELOG.md": f"Current Lens version {SOURCE}\n",
            "src/migrations/001.sql": f"-- Current Lens version {SOURCE}\n",
            "contract/info.json": f'{{"version":"{SOURCE}"}}\n',
        }
        for name, data in inputs.items():
            path = self.root / "lens" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(data)
        code, output = self.run_cli("--prepare", "lens=2.4.1", "--write")
        self.assertEqual(code, 0, output)
        for name, data in inputs.items():
            with self.subTest(path=name):
                self.assertEqual((self.root / "lens" / name).read_text(), data)
        self.assertIn("lens/src/build.generated.py", output)

    def test_unclear_new_files_fail_even_inside_documentation(self):
        doc = self.root / "lens/docs/guides/extra.md"
        doc.parent.mkdir(parents=True)
        doc.write_text("Lens 8.9.0\n")
        (self.root / "lens/new.json").write_text('{"lens":"8.9.0"}')
        code, output = self.run_cli()
        self.assertNotEqual(code, 0)
        for name in ("docs/guides/extra.md", "new.json"):
            self.assertIn(f"lens/{name}:1", output)

    def test_duplicate_source_keys_fail(self):
        self.source.write_text(
            '{"prepared_source":"3.1.2","prepared_source":"2.4.0","published_image":"2.3.2"}'
        )
        self.assertNotEqual(self.run_cli()[0], 0)

    def test_invalid_source_does_not_write(self):
        data = self.source.read_bytes()
        for version in ("1.0.0", "01.2.3", "2.4", "latest", "2.4.0-dev"):
            code, _ = self.run_cli("--prepare", "lens=" + version, "--write")
            self.assertNotEqual(code, 0)
            self.assertEqual(self.source.read_bytes(), data)


class CompatibilityRecordTests(unittest.TestCase):
    def test_checked_in_record_matches_product_and_client_sources(self):
        root = Path(__file__).resolve().parents[1]
        self.assertTrue(
            (root / "compatibility.json").is_file(), "missing suite compatibility record"
        )
        record = json.loads((root / "compatibility.json").read_text(encoding="utf-8"))
        self.assertEqual(record["format"], 1)
        for p in ("server", "matrix", "lens"):
            self.assertEqual(
                record["services"][p],
                json.loads((root / p / "release-versions.json").read_text(encoding="utf-8")),
            )
        for p, path in (("server", "clients"), ("matrix", "matrix/clients")):
            declared = json.loads((root / path / "compatibility.json").read_text(encoding="utf-8"))
            self.assertEqual(record["support"][p], declared)
        fixtures = record["contracts"]["lens"]["fixtures"]
        self.assertEqual(len(fixtures), 5)
        for path, digest in fixtures.items():
            self.assertEqual(hashlib.sha256((root / path).read_bytes()).hexdigest(), digest)
        self.assertEqual(
            record["contracts"]["matrix"]["contract_version"],
            (root / "server/contract/matrix/VERSION").read_text().strip(),
        )
        self.assertFalse(any(c["state"] == "tested" for c in record["combinations"]))

    def test_contract_identity_and_schema_details(self):
        import check_release_versions as release

        data = (Path(__file__).resolve().parents[1] / "compatibility.json").read_text(
            encoding="utf-8"
        )
        for key in ("publisher_revision", "bundle_digest", "contract_version"):
            with self.subTest(key=key):
                doc = json.loads(data)
                doc["contracts"]["matrix"][key] = "invalid"
                with self.assertRaises(ValueError):
                    release.validate_record(doc)
        doc = json.loads(data)
        doc["contracts"]["lens"]["fixtures"]["lens/tests/fixtures/embed.json"] = "missing"
        with self.assertRaises(ValueError):
            release.validate_record(doc)
        doc = json.loads(data)
        doc["combinations"][0]["client"] = ""
        with self.assertRaises(ValueError):
            release.validate_record(doc)

    def test_matrix_server_target_is_separate_from_the_wire_version(self):
        root = Path(__file__).resolve().parents[1]
        record = json.loads((root / "compatibility.json").read_text(encoding="utf-8"))
        pair = [
            row
            for row in record["combinations"]
            if row["service"] == "server" and row["client"] == "matrix"
        ]
        self.assertEqual(len(pair), 1)
        config = root / "matrix/src/munarium-matrix-server/src/config.rs"
        self.assertIn(
            f'const DEFAULT_TARGET_SERVER_VERSION: &str = "{pair[0]["version"]}";',
            config.read_text(encoding="utf-8"),
        )
        self.assertEqual(pair[0]["state"], "declared")

    def test_format_and_unsupported_test_claims_fail(self):
        import check_release_versions as release

        root = Path(__file__).resolve().parents[1]
        data = (root / "compatibility.json").read_text(encoding="utf-8")
        for bad in (2, True, "1"):
            record = json.loads(data)
            record["format"] = bad
            with self.assertRaises(ValueError):
                release.validate_record(record)
        for state, evidence in [
            ("tested", []),
            ("tested", ["candidate rehearsal"]),
            ("unknown", ["README.md"]),
            ("declared", []),
        ]:
            record = json.loads(data)
            record["combinations"][0].update(state=state, evidence=evidence)
            with self.assertRaises(ValueError):
                release.validate_record(record)


if __name__ == "__main__":
    unittest.main()
