#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Cut, verify and check the versioned Munarium Lens candidate wire fixtures.

    python -B scripts/wire_fixtures.py --out <dir>     # cut into empty <dir>
    python -B scripts/wire_fixtures.py --verify <dir>  # check <dir> against fixtures.lock
    python -B scripts/wire_fixtures.py --check <dir>   # compare <dir> against a fresh cut
    python -B scripts/wire_fixtures.py --self-test     # repeatability and negative controls

Stdlib only. Writes UTF-8, LF, no BOM so every platform produces identical bytes.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import sys
import tempfile
from pathlib import Path

SOURCE = Path(__file__).resolve().parents[1] / "fixtures" / "wire-v1"
FILES = ("VERSION", "routes.json", "refusals.json", "consumer-replies.json")
LOCK = "fixtures.lock"
BUNDLE = "munarium-lens-wire-fixtures"
STATUS = "candidate"
LOCK_KEYS = {"bundle", "status", "version", "digest", "files"}


def normalize_text(path: Path) -> str:
    """Read UTF-8 text, strip any BOM, and normalize line endings to LF."""
    raw = path.read_bytes()
    if raw.startswith(b"\xef\xbb\xbf"):
        raw = raw[3:]
    text = raw.decode("utf-8").replace("\r\n", "\n").replace("\r", "\n")
    if not text.endswith("\n"):
        text += "\n"
    return text


def digest_of(files: dict[str, str]) -> str:
    """Aggregate SHA-256 over sorted filename/hash lines."""
    listing = "".join(f"{files[name]}  {name}\n" for name in sorted(files))
    return hashlib.sha256(listing.encode("utf-8")).hexdigest()


def cut(source: Path, out: Path) -> dict[str, object]:
    """Write the normalized candidate fixture files and fixtures.lock into `out`."""
    if not source.is_dir():
        raise ValueError(f"source directory does not exist: {source}")
    if out.exists():
        if not out.is_dir():
            raise ValueError(f"--out {out}: target exists and is not a directory")
        if any(out.iterdir()):
            raise ValueError(f"--out {out}: directory is not empty")
    missing = [name for name in FILES if not (source / name).is_file()]
    if missing:
        raise ValueError(f"missing required fixture file(s) in {source}: {', '.join(missing)}")

    out.mkdir(parents=True, exist_ok=True)
    rendered: dict[str, bytes] = {}
    for name in sorted(FILES):
        rendered[name] = normalize_text(source / name).encode("utf-8")

    version = rendered["VERSION"].decode("utf-8").strip()
    if not version:
        raise ValueError("VERSION must not be empty")

    hashes: dict[str, str] = {}
    for name, content in rendered.items():
        (out / name).write_bytes(content)
        hashes[name] = hashlib.sha256(content).hexdigest()

    lock = {
        "bundle": BUNDLE,
        "status": STATUS,
        "version": version,
        "digest": digest_of(hashes),
        "files": hashes,
    }
    lock_bytes = (json.dumps(lock, indent=2, sort_keys=True) + "\n").encode("utf-8")
    (out / LOCK).write_bytes(lock_bytes)
    return lock


def verify(folder: Path) -> int:
    """Verify `folder` against its own fixtures.lock."""
    if not folder.is_dir():
        print(f"verify {folder}: not a directory", file=sys.stderr)
        return 1
    lock_path = folder / LOCK
    if not lock_path.is_file():
        print(f"verify {folder}: missing {LOCK}", file=sys.stderr)
        return 1

    try:
        lock = json.loads(lock_path.read_bytes().decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        print(f"verify {folder}: invalid {LOCK}: {error}", file=sys.stderr)
        return 1

    problems: list[str] = []
    if not isinstance(lock, dict) or set(lock) != LOCK_KEYS:
        problems.append(f"{LOCK} keys do not match {sorted(LOCK_KEYS)}")
        print("\n".join(problems), file=sys.stderr)
        return 1

    if lock["bundle"] != BUNDLE:
        problems.append(f"unexpected bundle: {lock['bundle']!r}")
    if lock["status"] != STATUS:
        problems.append(f"unexpected status: {lock['status']!r}")
    listed = lock["files"]
    if not isinstance(listed, dict) or set(listed) != set(FILES):
        problems.append(f"{LOCK} file list does not match {sorted(FILES)}")
        print("\n".join(problems), file=sys.stderr)
        return 1

    seen: set[str] = set()
    for entry in sorted(folder.iterdir()):
        if entry.name == "__pycache__":
            continue
        if entry.name == LOCK:
            continue
        if not entry.is_file():
            problems.append(f"UNLISTED_NON_FILE {entry.name}")
            continue
        seen.add(entry.name)
        if entry.name not in listed:
            problems.append(f"UNLISTED {entry.name}")
            continue
        content = entry.read_bytes()
        if b"\r" in content:
            problems.append(f"CR_LINE_ENDING {entry.name}")
        if listed[entry.name] != hashlib.sha256(content).hexdigest():
            problems.append(f"MODIFIED {entry.name}")

    for name in sorted(listed):
        if name not in seen:
            problems.append(f"MISSING {name}")

    version_path = folder / "VERSION"
    if version_path.is_file():
        actual_version = version_path.read_bytes().decode("utf-8", "replace").strip()
        if actual_version != lock["version"]:
            problems.append(
                f"VERSION mismatch: file={actual_version!r} lock={lock['version']!r}"
            )

    if digest_of(listed) != lock["digest"]:
        problems.append("digest does not match locked file hashes")

    if problems:
        for problem in problems:
            print(problem, file=sys.stderr)
        print(f"verify {folder}: {len(problems)} problem(s)", file=sys.stderr)
        return 1

    print(
        f"verify {folder}: {len(listed)} files, version {lock['version']}, "
        f"digest {lock['digest'][:16]}... - ok"
    )
    return 0


def check(folder: Path, source: Path = SOURCE) -> int:
    """Confirm `folder` matches a fresh cut from `source` byte for byte."""
    if verify(folder) != 0:
        return 1
    with tempfile.TemporaryDirectory() as tmp:
        fresh = Path(tmp) / "fresh"
        cut(source, fresh)
        actual_names = {
            p.name for p in folder.iterdir() if p.name != "__pycache__" and p.is_file()
        }
        expected_names = {p.name for p in fresh.iterdir() if p.is_file()}
        problems: list[str] = []
        for name in sorted(actual_names | expected_names):
            if name not in expected_names:
                problems.append(f"EXTRA {name}")
            elif name not in actual_names:
                problems.append(f"MISSING {name}")
            elif (folder / name).read_bytes() != (fresh / name).read_bytes():
                problems.append(f"DIFFERS {name}")
    if problems:
        for problem in problems:
            print(problem, file=sys.stderr)
        print(f"check {folder}: {len(problems)} difference(s) from fresh cut", file=sys.stderr)
        return 1
    print(f"check {folder}: identical to fresh cut from {source}")
    return 0


def self_test(source: Path = SOURCE) -> int:
    """Prove repeatability and verify negative controls."""
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        first = root / "first"
        second = root / "second"
        cut(source, first)
        cut(source, second)

        names_first = {p.name: p.read_bytes() for p in first.iterdir()}
        names_second = {p.name: p.read_bytes() for p in second.iterdir()}
        if names_first != names_second:
            print("self-test: two cuts were not byte-identical", file=sys.stderr)
            return 1
        if verify(first) != 0 or check(first, source) != 0:
            print("self-test: fresh cut failed verify/check", file=sys.stderr)
            return 1

        # Negative controls on isolated copies.
        controls = [
            ("modified", lambda d: (d / "routes.json").write_bytes((d / "routes.json").read_bytes() + b" ")),
            ("missing", lambda d: (d / "refusals.json").unlink()),
            ("unlisted", lambda d: (d / "extra.json").write_bytes(b"{}\n")),
            ("missing_lock", lambda d: (d / LOCK).unlink()),
        ]
        for label, mutate in controls:
            copy = root / label
            shutil.copytree(first, copy)
            mutate(copy)
            if verify(copy) == 0:
                print(f"self-test: negative control {label} unexpectedly passed", file=sys.stderr)
                return 1
    print(f"self-test: two cuts identical, {len(FILES)} files, negative controls passed")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--out", type=Path, help="cut fixtures into a new or empty directory")
    group.add_argument("--verify", type=Path, help="verify a cut directory against fixtures.lock")
    group.add_argument("--check", type=Path, help="compare a cut directory against a fresh cut")
    group.add_argument("--self-test", action="store_true", help="run repeatability and negative controls")
    args = parser.parse_args(argv)
    try:
        if args.out is not None:
            lock = cut(SOURCE, args.out.resolve())
            print(
                f"cut {args.out}: {len(lock['files'])} files, version {lock['version']}, "
                f"digest {lock['digest'][:16]}..."
            )
            return 0
        if args.verify is not None:
            return verify(args.verify.resolve())
        if args.check is not None:
            return check(args.check.resolve(), SOURCE)
        return self_test(SOURCE)
    except (OSError, ValueError, json.JSONDecodeError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
