# SPDX-License-Identifier: Apache-2.0
"""The wire fixture cut: complete, repeatable and checked against its lock."""

import contextlib
import hashlib
import io
import json
import shutil
import tempfile
import unittest
from pathlib import Path

import wire_fixtures

FILES = {"VERSION", "routes.json", "refusals.json", "consumer-replies.json"}
LOCK = "fixtures.lock"
OPERATIONS = {"readyz", "models", "embeddings", "rerank"}


def run(*arguments):
    """The tool's exit status, with its output kept out of the test log."""
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        return wire_fixtures.main([str(argument) for argument in arguments])


class WireFixtureTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.cut = self.folder / "cut"
        self.assertEqual(run("--out", self.cut), 0)

    def contents(self, folder):
        return {path.name: path.read_bytes() for path in folder.iterdir()}

    def lock(self, folder):
        return json.loads((folder / LOCK).read_text(encoding="utf-8"))

    def test_a_cut_holds_the_fixtures_and_a_lock(self):
        self.assertEqual(set(self.contents(self.cut)), FILES | {LOCK})
        lock = self.lock(self.cut)
        self.assertEqual(set(lock), {"bundle", "status", "version", "digest", "files"})
        self.assertEqual(lock["status"], "candidate")
        self.assertEqual(
            lock["version"], (self.cut / "VERSION").read_text(encoding="utf-8").strip()
        )
        self.assertEqual(set(lock["files"]), FILES)
        for name, content in self.contents(self.cut).items():
            self.assertNotIn(b"\r", content, name)
            self.assertTrue(content.endswith(b"\n"), name)

    def test_cuts_are_identical_whatever_the_checkout_line_endings(self):
        source = self.folder / "source"
        shutil.copytree(wire_fixtures.SOURCE, source)
        for path in source.iterdir():
            path.write_bytes(path.read_bytes().replace(b"\r\n", b"\n").replace(b"\n", b"\r\n"))
        again = self.folder / "again"
        wire_fixtures.cut(source, again)
        self.assertEqual(self.contents(again), self.contents(self.cut))

    def test_a_cut_never_writes_into_a_folder_that_has_content(self):
        before = self.contents(self.cut)
        self.assertNotEqual(run("--out", self.cut), 0)
        self.assertEqual(self.contents(self.cut), before)

    def test_verify_rejects_a_changed_missing_or_unlisted_file(self):
        self.assertEqual(run("--verify", self.cut), 0)

        def change(folder):
            path = folder / "routes.json"
            path.write_bytes(path.read_bytes().replace(b"204", b"200", 1))

        def relock(folder):
            lock = self.lock(folder)
            lock["digest"] = "0" * 64
            (folder / LOCK).write_text(json.dumps(lock), encoding="utf-8")

        def windows_line_endings(folder):
            path = folder / "routes.json"
            path.write_bytes(path.read_bytes().replace(b"\n", b"\r\n"))
            lock = self.lock(folder)
            lock["files"]["routes.json"] = hashlib.sha256(path.read_bytes()).hexdigest()
            lock["digest"] = wire_fixtures.digest_of(lock["files"])
            (folder / LOCK).write_text(json.dumps(lock), encoding="utf-8")

        for name, edit in {
            "changed": change,
            "missing": lambda folder: (folder / "refusals.json").unlink(),
            "unlisted": lambda folder: (folder / "extra.json").write_text("{}\n"),
            "digest": relock,
            "relocked line endings": windows_line_endings,
            "no lock": lambda folder: (folder / LOCK).unlink(),
        }.items():
            with self.subTest(name):
                copy = self.folder / name
                shutil.copytree(self.cut, copy)
                edit(copy)
                self.assertNotEqual(run("--verify", copy), 0)
                self.assertNotEqual(run("--check", copy), 0)

    def test_check_rejects_a_valid_cut_of_another_source(self):
        self.assertEqual(run("--check", self.cut), 0)
        source = self.folder / "source"
        shutil.copytree(wire_fixtures.SOURCE, source)
        path = source / "refusals.json"
        path.write_bytes(path.read_bytes().replace(b"overloaded", b"busy"))
        other = self.folder / "other"
        wire_fixtures.cut(source, other)
        self.assertEqual(run("--verify", other), 0)
        self.assertNotEqual(run("--check", other), 0)

    def test_consumer_replies_state_the_rule_each_one_keeps_or_breaks(self):
        replies = json.loads((self.cut / "consumer-replies.json").read_text(encoding="utf-8"))
        cases = replies["cases"]
        self.assertEqual(len({case["id"] for case in cases}), len(cases))
        for case in cases:
            with self.subTest(case["id"]):
                self.assertEqual(
                    set(case), {"id", "operation", "request", "response", "accept", "rule"}
                )
                self.assertIn(case["operation"], OPERATIONS)
                self.assertEqual(set(case["response"]), {"status", "headers", "body"})
                self.assertIsInstance(case["accept"], bool)
                self.assertTrue(case["rule"])
                # The call a consumer makes: the request body, or null for a GET.
                self.assertEqual(
                    case["request"] is None, case["operation"] in {"readyz", "models"}
                )
        for operation in ("embeddings", "rerank"):
            for accept in (True, False):
                self.assertTrue(
                    [c for c in cases if c["operation"] == operation and c["accept"] is accept],
                    f"{operation}: no reply with accept={accept}",
                )


if __name__ == "__main__":
    unittest.main()
