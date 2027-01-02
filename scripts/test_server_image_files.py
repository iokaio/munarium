# SPDX-License-Identifier: Apache-2.0
"""The image build of Server sees every file that its Rust code compiles in.

Cargo in a checkout has every file, so a file that server/.dockerignore keeps
out of the build breaks only the image. This reads the source of the packages
in server/Dockerfile and of their local dependencies. It follows `mod`, leaves
out code under `cfg(test)`, and counts optional code as compiled. It does not
read build scripts or expand macros: a path that it cannot resolve is an error.
"""

import re
import tomllib
import unittest
from pathlib import Path, PurePosixPath

SERVER = Path(__file__).resolve().parents[1] / "server"
TOKEN = re.compile(
    r"""//[^\n]*|/\*.*?\*/"""
    r"""|(?<!\w)b?r(?P<hash>\#*)"(?P<raw>.*?)"(?P=hash)"""
    r"""|"(?P<text>(?:\\.|[^"\\])*)\""""
    r"""|'(?:\\[^\n]*?|[^\\'])'""",
    re.DOTALL,
)
TEST = re.compile(r"#(!?)\[\s*cfg\s*\(\s*(?:test|all\s*\(\s*test\b[^\]]*\))\s*\)\s*\]")
MODULE = re.compile(r"((?:#\[[^\]]*\]\s*)*)(?:\bpub(?:\s*\([^)]*\))?\s+)?\bmod\s+(\w+)\s*([;{])")
EMBED = re.compile(r"\b(include_str|include_bytes|include|migrate)\s*!\s*([(\[{])")
# These items can contain a comma or a brace before their end.
STATEMENT = re.compile(r"(?:use|let|type|static|const(?!\s+(?:fn|unsafe|async)))\b")
ITEM = re.compile(
    r"(?:mod|fn|struct|enum|union|trait|impl|extern|unsafe|async|const|macro_rules)\b"
)


def included(patterns, path):
    """Docker's rule: the last pattern that matches the file or a parent decides."""
    parts = PurePosixPath(path).parts
    result = True
    for line in patterns.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        keep = line.startswith("!")
        pattern = line.removeprefix("!").strip("/")
        expression = re.escape(pattern).replace(r"\*\*/", "(?:.*/)?").replace(r"\*\*", ".*")
        expression = expression.replace(r"\*", "[^/]*").replace(r"\?", "[^/]")
        if any(
            re.fullmatch(expression, "/".join(parts[:n])) for n in range(1, len(parts) + 1)
        ):
            result = keep
    return result


def close(code, at):
    """The position after the bracket that closes the one at `at`."""
    depth = 0
    for i in range(at, len(code)):
        depth += (code[i] in "([{") - (code[i] in ")]}")
        if depth == 0:
            return i + 1
    raise ValueError("unbalanced brackets")


def item_end(code, at):
    while (found := re.compile(r"\s*(?:#\[|pub(?:\s*\([^)]*\))?\s)").match(code, at)) is not None:
        at = close(code, found.end() - 1) if found[0].endswith("[") else found.end()
    at += len(code[at:]) - len(code[at:].lstrip())
    statement, item = STATEMENT.match(code, at), ITEM.match(code, at)
    while at < len(code):
        if code[at] in "([{":
            brace = code[at] == "{"
            at = close(code, at)
            if brace and not statement:
                return at
        elif code[at] == ";" or code[at] == "," and not (statement or item):
            return at + 1
        elif code[at] in ")]}":
            return at
        else:
            at += 1
    return at


def production(source):
    """Source without comments, literals and test code, and its literals by position."""
    literals = {}

    def blank(token):
        value = token["raw"] if token["raw"] is not None else token["text"]
        if value is not None:
            literals[token.start()] = value
        return re.sub(r"[^\n]", " ", token[0])

    code = TOKEN.sub(blank, source)
    while (test := TEST.search(code)) is not None:
        end = len(code) if test[1] else item_end(code, test.end())
        code = code[: test.start()] + re.sub(r"[^\n]", " ", code[test.start() : end]) + code[end:]
    return code, literals


def embedded(package, root):
    """Files that the crate with this root file compiles in."""
    files, pending = set(), [(root, root.parent)]
    while pending:
        file, children = pending.pop()
        if file in files:
            continue
        files.add(file)
        source = file.read_text(encoding="utf-8")
        code, literals = production(source)

        def strings(start, end):
            return [literals[at] for at in sorted(literals) if start <= at < end]

        inline = [
            (found[2], found.end() - 1, close(code, found.end() - 1))
            for found in MODULE.finditer(code)
            if found[3] == "{"
        ]
        for found in MODULE.finditer(code):
            if found[3] == "{":
                continue
            folder = children.joinpath(*(n for n, a, b in inline if a < found.start() < b))
            named = re.search(r"#\[\s*path\b[^\]]*\]", found[1])
            if named:
                at = found.start() + named.start()
                target = file.parent / strings(at, at + len(named[0]))[0]
                pending.append((target, target.parent))
                continue
            flat, nested = folder / f"{found[2]}.rs", folder / found[2] / "mod.rs"
            pending.append((flat if flat.is_file() else nested, folder / found[2]))
        for found in EMBED.finditer(code):
            end = close(code, found.end() - 1)
            argument = re.sub(r"\s+", "", code[found.end() : end - 1]).rstrip(",")
            values = strings(found.end(), end)
            base = package if found[1] == "migrate" else file.parent
            if argument.startswith("$"):
                # A macro passes the path on: take the relative paths of this file.
                values = [v for v in strings(0, len(source)) if v.startswith("../")]
            elif argument == "concat!(env!(),)" and values[0] == "CARGO_MANIFEST_DIR":
                base, values = package, ["".join(values[1:]).lstrip("/")]
            elif argument == "concat!(env!(),)" and values[0] == "OUT_DIR":
                continue
            elif argument or len(values) > 1:
                values = []
            elif found[1] == "migrate" and not values:
                values = ["migrations"]
            if not values:
                raise ValueError(f"{file}: cannot resolve {found[1]}!({argument})")
            for value in values:
                target = (base / value).resolve()
                if found[1] == "include":
                    pending.append((target, target.parent))
                elif found[1] == "migrate":
                    files.add(target)
                    files.update(target.iterdir())
                else:
                    files.add(target)
    return files


def packages(server):
    """Folders of the packages that the Dockerfile builds and their local dependencies."""
    workspace = tomllib.loads((server / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    dockerfile = (server / "Dockerfile").read_text(encoding="utf-8")
    command = re.search(r"cargo build [^&]*", dockerfile)[0]
    pending = [server / "src" / name for name in re.findall(r"-p (\S+)", command)]
    found = set()
    while pending:
        folder = pending.pop().resolve()
        if folder in found:
            continue
        found.add(folder)
        manifest = tomllib.loads((folder / "Cargo.toml").read_text(encoding="utf-8"))
        for table in (manifest, *manifest.get("target", {}).values()):
            for name, value in {
                **table.get("dependencies", {}),
                **table.get("build-dependencies", {}),
            }.items():
                base = folder
                if isinstance(value, dict) and value.get("workspace"):
                    base, value = server, workspace["dependencies"][name]
                if isinstance(value, dict) and "path" in value:
                    pending.append(base / value["path"])
    return found


def image_files(server):
    files = set()
    for package in packages(server):
        manifest = tomllib.loads((package / "Cargo.toml").read_text(encoding="utf-8"))
        targets = [manifest.get("lib", {}), *manifest.get("bin", [])]
        roots = {package / name for name in ("build.rs", "src/lib.rs", "src/main.rs")}
        roots |= {package / target["path"] for target in targets if "path" in target}
        roots |= {*(package / "src/bin").glob("*.rs")}
        for root in roots:
            if root.is_file():
                files |= embedded(package, root)
    return {file.resolve().relative_to(server.resolve()).as_posix() for file in files}


class ServerImageFilesTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.files = image_files(SERVER)
        cls.ignore = (SERVER / ".dockerignore").read_text(encoding="utf-8")

    def missing(self, patterns):
        return sorted(path for path in self.files if not included(patterns, path))

    def test_every_compiled_file_exists_and_is_in_the_build_context(self):
        self.assertEqual([path for path in sorted(self.files) if not (SERVER / path).exists()], [])
        self.assertEqual(self.missing(self.ignore), [])

    def test_known_inputs_are_found_and_test_inputs_are_not(self):
        known = {
            "docs/api/errors.md",
            "runbooks/applications/customer-support.yaml",
            "contract/platform-stage1/foundation.schema.json",
            "src/munarium-store-pg/src/curation/review.sql",
            "src/munarium-store-pg/migrations/0001_tenants.sql",
            "src/munarium-cli/src/main.rs",
        }
        self.assertEqual(known - self.files, set())
        tests = {"docs/log-events.md", "docs/ops/quota-routes.tsv", "docs/guides/datastore.md"}
        self.assertEqual(tests & self.files, set())

    def test_an_exclusion_of_a_compiled_file_is_found(self):
        line = "!docs/api/errors.md\n"
        self.assertEqual(self.ignore.count(line), 1)
        without = self.ignore.replace(line, "")
        self.assertEqual(self.missing(without), ["docs/api/errors.md"])
        # The last matching pattern decides, so the exception must come last.
        self.assertEqual(self.missing(line + without), ["docs/api/errors.md"])
        for pattern in ("runbooks/", "**/migrations", "**/*.sql", "contract"):
            with self.subTest(pattern=pattern):
                self.assertTrue(self.missing(self.ignore + pattern + "\n"))

    def test_source_forms(self):
        code, literals = production(
            """
            // include_str!("comment.txt")
            #[cfg(test)]
            #[allow(dead_code)]
            pub(crate) fn only_test<A, B>(a: A, b: B) { include_str!("test.txt"); }
            #[cfg(all(test, feature = "x"))]
            use a::{b, c};
            #[cfg(test)]
            mod tests;
            #[cfg(test)]
            mod more { fn f() { let s = '{'; include_str!("more.txt"); } }
            #[cfg(any(test, feature = "x"))]
            const B: &[u8] = include_bytes!(
                "next-line.bin"
            );
            fn f<'a>(x: &'a str) {
                S { #[cfg(test)] hidden: include_str!("field.txt"), shown: g(r#"raw"#) }
            }
            """
        )
        self.assertEqual([m[1] for m in EMBED.finditer(code)], ["include_bytes"])
        kept = [value for at, value in sorted(literals.items()) if code[:at].count("fn f<")]
        self.assertEqual(kept, ["field.txt", "raw"])
        self.assertNotIn("mod", code)
        self.assertNotIn("hidden", code)
        self.assertIn("shown", code)


if __name__ == "__main__":
    unittest.main()
