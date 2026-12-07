# SPDX-License-Identifier: Apache-2.0
"""Create an immutable landing snapshot from fictional text documents."""

import argparse
import hashlib
import json
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("documents", type=Path)
    parser.add_argument("export_root", type=Path)
    parser.add_argument("snapshot", help="new directory name and snapshot ID")
    parser.add_argument("--activate", action="store_true", help="publish this snapshot at manifest.json")
    args = parser.parse_args()
    if not args.snapshot or not args.snapshot.isascii() or not all(
        c.isalnum() or c in "-_" for c in args.snapshot
    ):
        parser.error("snapshot must contain only ASCII letters, digits, - or _")
    documents = args.documents.resolve(strict=True)
    root = args.export_root.resolve()
    if documents == root or documents in root.parents or root in documents.parents:
        parser.error("documents and export root must be separate directories")
    files = sorted(documents.iterdir())
    if not files or any(p.is_symlink() or not p.is_file() or p.suffix.lower() not in {".md", ".txt"} for p in files):
        parser.error("documents must contain only regular Markdown or text files")
    rows = [(p.name, p.read_text(encoding="utf-8")) for p in files]
    destination = root / args.snapshot
    destination.mkdir(parents=True, exist_ok=False)
    data = destination / "rows.jsonl"
    with data.open("w", encoding="utf-8", newline="\n") as handle:
        for name, content in rows:
            handle.write(json.dumps({"id": name, "content": content}, ensure_ascii=False) + "\n")
    manifest = {
        "snapshotId": args.snapshot,
        "format": "jsonl",
        "keys": ["id"],
        "schema": [{"name": "id", "type": "string"}, {"name": "content", "type": "string"}],
        "files": [{"path": f"{args.snapshot}/rows.jsonl", "sha256": hashlib.sha256(data.read_bytes()).hexdigest(), "rows": len(rows)}],
    }
    (destination / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    if args.activate:
        temporary = root / f".{args.snapshot}.manifest.tmp"
        temporary.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
        temporary.replace(root / "manifest.json")
    print(f"Created snapshot {args.snapshot} containing {len(rows)} records")


if __name__ == "__main__":
    main()
