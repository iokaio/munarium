# SPDX-License-Identifier: Apache-2.0
"""Independent failure controls for the shared gate execution contract."""

import copy
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest.mock import Mock, call, patch

import check_code_mode_tests
import test_validation
from check_matrix_contract import VENDORED, check as check_matrix_contract
from matrix_pin import PIN_RS, pin_matrix_root, tracked_values
from check_matrix_management import CLIENT, DTO, errors as management_errors
from check_gate_equivalence import BASELINE, ROOT, check, check_agent_guidance
from gate_catalog import (
    CRATE_TABLE,
    CRATE_TABLE_HEADER,
    boundaries,
    check_crate_table,
    crate_table,
    dependency_names,
    destructive_ddl,
    execute,
    load,
)

PIN_CHECKOUT = "munarium-matrix-pin"
MATRIX_COMMANDS = [
    ["{python}", "tools/check_matrix_contract.py"],
    ["{python}", "tools/matrix_pin.py", "--check"],
    ["{python}", "tools/check_matrix_management.py"],
]
COMPAT_COMMANDS = [
    [
        "{python}", "-m", "unittest", "discover",
        "-s", "tools/compat", "-p", "test_compat.py",
    ],
]
CODE_MODE_TESTS = [
    "cargo", "test", "--locked", "-p", "munarium-server", "--lib",
    "--features", "code-mode",
]

WITHOUT_CODE_MODE = [
    "cargo", "test", "--locked", "-p", "munarium-server", "--no-default-features",
]
CLIPPY_WITHOUT = [
    "cargo", "clippy", "--locked", "-p", "munarium-server",
    "--no-default-features", "--all-targets", "--", "-D", "warnings",
]


def git_fixture(root):
    """Commit `root/contract` in a new repository there. Returns the environment used.

    It leaves out every GIT_ variable of the caller: GIT_DIR would send these
    commands, which write, to the caller's repository instead.
    """
    env = {
        **{name: value for name, value in os.environ.items() if not name.upper().startswith("GIT_")},
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_AUTHOR_NAME": "fixture",
        "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
        "GIT_COMMITTER_NAME": "fixture",
        "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
    }
    for argv in (
        ["git", "init", "-q"],
        ["git", "add", "contract"],
        ["git", "commit", "-q", "--no-gpg-sign", "-m", "fixture"],
    ):
        subprocess.run(argv, cwd=root, env=env, check=True, capture_output=True)
    return env


def catalog_step(catalog, step_id):
    return next(step for step in catalog["steps"] if step["id"] == step_id)


class CrateTableTests(unittest.TestCase):
    """The committed crate table, checked against graphs built for each case."""

    def setUp(self):
        self.server = ROOT / "server"
        self.text = (ROOT / CRATE_TABLE).read_text(encoding="utf-8")
        self.rows = crate_table(self.text)

    def metadata(self, *edges, drop=()):
        """Cargo metadata whose graph equals the table, plus or minus edges."""
        graph = {
            (crate, name): None
            for crate, rule in self.rows.items()
            for name in rule["depends"]
        }
        graph.update({(edge[0], edge[1]): (*edge, None)[2] for edge in edges})
        for edge in drop:
            del graph[edge]
        names = {name for edge in graph for name in edge} | self.rows.keys()
        return {
            "packages": [
                {
                    "id": name,
                    "name": name,
                    "manifest_path": str(
                        self.server / "src" / name / "Cargo.toml"
                        if name in self.rows
                        else self.server / "elsewhere" / name / "Cargo.toml"
                    ),
                }
                for name in sorted(names)
            ],
            "workspace_members": sorted(self.rows.keys()),
            "resolve": {
                "nodes": [
                    {
                        "id": name,
                        "deps": [
                            {"pkg": to, "dep_kinds": [{"kind": kind}]}
                            for (crate, to), kind in graph.items()
                            if crate == name
                        ],
                    }
                    for name in sorted(names)
                ]
            },
        }

    def problem(self, metadata, text=None):
        with self.assertRaises(ValueError) as caught:
            check_crate_table(text or self.text, metadata, self.server)
        return str(caught.exception)

    def test_matching_graph_passes(self):
        check_crate_table(self.text, self.metadata(), self.server)
        # Build and development dependencies are not part of the table.
        for kind in ("dev", "build"):
            edge = ("munarium-store-pg", "munarium-api-types", kind)
            check_crate_table(self.text, self.metadata(edge), self.server)

    def test_every_forbidden_name_of_every_row_is_rejected(self):
        for crate, rule in self.rows.items():
            for pattern in rule["banned"]:
                name = pattern.replace("*", "-example")
                with self.subTest(crate=crate, name=name):
                    expected = f"{crate}: reaches forbidden {name}"
                    self.assertIn(expected, self.problem(self.metadata((crate, name))))
                    indirect = self.metadata((crate, "middle"), ("middle", name))
                    self.assertIn(expected, self.problem(indirect))

    def test_table_keeps_the_required_layers(self):
        # Written out here, so a weaker table fails even if the graph matches it.
        for crate, name in (
            ("munarium-core", "sqlx"),
            ("munarium-core", "axum"),
            ("munarium-core", "tonic"),
            ("munarium-core", "reqwest"),
            ("munarium-core", "utoipa"),
            ("munarium-core", "munarium-api-types"),
            ("munarium-access", "axum"),
            ("munarium-api-types", "munarium-core"),
            ("munarium-datastore", "munarium-core"),
            ("munarium-providers", "munarium-store-pg"),
            ("munarium-store-mem", "munarium-api-types"),
            ("munarium-store-pg", "munarium-api-types"),
            ("munarium-store-pg", "munarium-proto"),
            ("munarium-store-pg", "munarium-providers"),
            ("munarium-store-objects", "sqlx"),
            ("munarium-extract", "reqwest"),
            ("munarium-retrieval-pg", "munarium-api-types"),
            ("munarium-retrieval", "munarium-api-types"),
            ("munarium-server", "munarium-matrix-client"),
        ):
            with self.subTest(crate=crate, name=name):
                self.assertIn(
                    f"{crate}: reaches forbidden {name}",
                    self.problem(self.metadata((crate, name))),
                )

    def test_table_keeps_the_complete_rows(self):
        # These rows list every dependency; losing "only" would allow new ones.
        self.assertLessEqual(
            {
                "munarium-core",
                "munarium-platform-identity",
                "munarium-access",
                "munarium-datastore",
                "munarium-proto",
                "munarium-api-types",
                "munarium-api-conv",
                "munarium-shapes",
                "munarium-runbooks",
            },
            {crate for crate, rule in self.rows.items() if rule["only"]},
        )

    def test_limits_rejects_even_an_external_dependency(self):
        self.assertIn(
            "munarium-limits: depends on serde, which its row omits",
            self.problem(self.metadata(("munarium-limits", "serde"))),
        )

    def test_unlisted_and_stale_dependencies_are_rejected(self):
        for name in ("munarium-access", "munarium-from-a-registry"):
            extra = self.metadata(("munarium-store-pg", name))
            self.assertIn(
                f"munarium-store-pg: depends on {name}, which its row omits",
                self.problem(extra),
            )
        unknown = self.metadata(("munarium-core", "axum", "normal"))
        self.assertIn("munarium-core: reaches forbidden axum", self.problem(unknown))
        # Only a row marked "only" lists every external crate.
        check_crate_table(
            self.text, self.metadata(("munarium-store-pg", "tracing")), self.server
        )
        self.assertIn(
            "munarium-core: depends on tracing",
            self.problem(self.metadata(("munarium-core", "tracing"))),
        )
        stale = self.metadata(drop=[("munarium-store-objects", "munarium-datastore")])
        self.assertIn("munarium-datastore, not a dependency", self.problem(stale))

    def test_missing_stale_and_malformed_rows_are_rejected(self):
        lines = self.text.splitlines()
        row = next(line for line in lines if line.startswith("| `munarium-cli` |"))
        without = self.text.replace(row + "\n", "")
        self.assertIn("munarium-cli: no row", self.problem(self.metadata(), without))
        stale = self.text.replace(row, row + "\n| `gone` | nothing | `axum` |")
        self.assertIn("gone: no such crate", self.problem(self.metadata(), stale))
        for text in (
            "",
            self.text.replace(CRATE_TABLE_HEADER, "| Crate |"),
            self.text + "\n" + CRATE_TABLE_HEADER + "\n",
            f"{CRATE_TABLE_HEADER}\n|---|---|---|\n",
            self.text.replace(row, row + "\n" + row),
            self.text.replace(row, "| `munarium-cli` | reqwest | `axum` |"),
            self.text.replace(row, "| `munarium-cli` | `reqwest` | storage |"),
            self.text.replace(row, "| `munarium-cli` | `reqwest` |"),
            self.text.replace(row, "| cli | `reqwest` | `axum` |"),
        ):
            with self.subTest(text=text[-80:]), self.assertRaises(ValueError):
                crate_table(text)

    def test_empty_metadata_is_not_a_clean_graph(self):
        metadata = self.metadata()
        metadata["workspace_members"] = []
        self.assertIn("lists no crate", self.problem(metadata))


class CatalogTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def test_catalog_schema_failures(self):
        data = load()
        for edit in (
            lambda d: d.update(steps=[]),
            lambda d: d["steps"].append(d["steps"][0]),
            lambda d: d["steps"][0].update(required=False),
            lambda d: d["steps"][0].update(depends_on=["absent"]),
            lambda d: d["steps"][0].update(depends_on=[d["steps"][0]["id"]]),
            lambda d: d["steps"][0].update(cwd="../outside"),
            lambda d: d["steps"][0].update(commands=[]),
        ):
            broken = copy.deepcopy(data)
            edit(broken)
            path = self.root / "catalog.json"
            path.write_text(json.dumps(broken), encoding="utf-8")
            with self.assertRaises(ValueError):
                load(path)

    def test_command_failure_stops_before_successful_parser(self):
        runner = Mock(return_value=subprocess.CompletedProcess([], 7))
        with self.assertRaises(RuntimeError):
            execute(
                {
                    "id": "fixture",
                    "cwd": ".",
                    "prerequisites": [],
                    "commands": [["bad"], ["parser"]],
                },
                self.root,
                runner,
            )
        self.assertEqual(runner.call_count, 1)

    def test_working_directory_and_argument_boundaries(self):
        runner = Mock(return_value=subprocess.CompletedProcess([], 0))
        execute(
            {
                "id": "fixture",
                "cwd": "server",
                "prerequisites": [],
                "commands": [["tool", "two words", ";literal"]],
            },
            self.root,
            runner,
        )
        runner.assert_called_once_with(
            ["tool", "two words", ";literal"], cwd=self.root / "server", check=False
        )

    def test_missing_prerequisite_cannot_be_skipped_as_success(self):
        runner = Mock()
        with self.assertRaises(RuntimeError):
            execute(
                {
                    "id": "fixture",
                    "cwd": ".",
                    "prerequisites": ["nonexistent-p16-tool"],
                    "commands": [["tool"]],
                },
                self.root,
                runner,
            )
        runner.assert_not_called()

    def test_matrix_contract_check_uses_standalone_publisher(self):
        runner = Mock()
        source = self.root / "munarium-matrix"
        check_matrix_contract(source, runner)
        publisher = source / "contract" / "publish.py"
        self.assertEqual(
            runner.call_args_list,
            [
                call(
                    [sys.executable, str(publisher), "--self-test"], check=True
                ),
                call(
                    [sys.executable, str(publisher), "--check", str(VENDORED)],
                    check=True,
                ),
            ],
        )

    def test_matrix_gate_runs_both_checkers_and_compat_gate_runs_harness_tests(self):
        catalog = load()
        for step_id, commands in (
            ("contract.matrix", MATRIX_COMMANDS),
            ("compat.regression", COMPAT_COMMANDS),
        ):
            with self.subTest(step=step_id):
                step = catalog_step(catalog, step_id)
                self.assertEqual(step["commands"], commands)
                self.assertTrue(step["required"])
                self.assertEqual(step["cwd"], "server")
                self.assertEqual(step["prerequisites"], ["py"])

    def test_regeneration_gate_runs_the_whole_module(self):
        step = catalog_step(load(), "regenerate.regression")
        self.assertEqual(
            step["commands"], [["{python}", "-m", "unittest", "tools.test_regenerate"]]
        )
        self.assertTrue(step["required"])
        self.assertEqual(step["cwd"], "server")
        self.assertEqual(step["prerequisites"], ["py", "git"])
        local = (ROOT / "server/gates.ps1").read_text(encoding="utf-8")
        self.assertRegex(local, r"(?m)^ +Add-CatalogSteps @\([^)]*'regenerate\.regression'")

    def test_workspace_gate_runs_every_test_program(self):
        step = catalog_step(load(), "tests.workspace")
        self.assertEqual(
            step["commands"], [["cargo", "test", "--workspace", "--no-fail-fast"]]
        )
        self.assertTrue(step["required"])
        self.assertEqual(step["cwd"], "server")

    def test_code_mode_gate_lists_its_tests_and_then_runs_them(self):
        catalog = load()
        for step_id, command, before in (
            ("inventory.code-mode", ["{python}", "tools/check_code_mode_tests.py"], []),
            ("tests.code-mode", CODE_MODE_TESTS, ["inventory.code-mode"]),
            ("tests.without-code-mode", WITHOUT_CODE_MODE, ["inventory.code-mode"]),
        ):
            with self.subTest(step=step_id):
                step = catalog_step(catalog, step_id)
                self.assertEqual(step["commands"], [command])
                self.assertEqual(step["depends_on"], before)
                self.assertTrue(step["required"])
                self.assertEqual(step["cwd"], "server")
        local = (ROOT / "server/tools/validation-tiers.ps1").read_text(encoding="utf-8")
        lint = catalog_step(catalog, "clippy.without-code-mode")
        self.assertTrue(lint["required"])
        self.assertEqual(lint["commands"], [
            CLIPPY_WITHOUT,
            CLIPPY_WITHOUT[:6] + ["--features", "vector-diskann"] + CLIPPY_WITHOUT[6:],
        ])
        gates = (ROOT / "server/gates.ps1").read_text(encoding="utf-8")
        self.assertRegex(gates, r"(?m)^ +Add-CatalogSteps @\([^)]*'clippy\.without-code-mode'")
        for step_id in ("inventory.code-mode", "tests.code-mode", "tests.without-code-mode"):
            self.assertEqual(local.count(f"Invoke-CatalogCommand '{step_id}'"), 1)
            self.assertEqual(local.count(f"Add-ValidationStep '{step_id}'"), 1)
            block = local.split(f"Add-ValidationStep '{step_id}'", 1)[1].split(
                "Add-ValidationStep", 1
            )[0]
            self.assertIn("MUNARIUM_TEST_DATABASE_URL = $script:Validation.DatabaseUrl", block)
            if step_id.startswith("tests."):
                self.assertIn(f"Invoke-CatalogCommand '{step_id}' -Tests", block)
                self.assertIn("-DependsOn @('postgres.setup','inventory.code-mode')", block)

    def test_code_mode_tests_must_exist_and_run(self):
        def run(feature, ignored, *, default=None, without=("legacy::only",), skipped=()):
            """Model the three builds and both ignored lists."""

            def cargo(command, **_):
                listed = ["api::old", "db::old"]
                if "--no-default-features" in command:
                    listed = skipped if "--ignored" in command else listed + list(without)
                elif "--features" in command:
                    self.assertIn("code-mode", command)
                    listed = ignored if "--ignored" in command else listed + feature
                else:
                    listed += feature if default is None else default
                text = "".join(f"{name}: test\n" for name in listed)
                text += f"\n{len(listed)} tests, 0 benchmarks\n"
                return subprocess.CompletedProcess(command, 0, stdout=text)

            return cargo

        database = {"MUNARIUM_TEST_DATABASE_URL": "postgres://test"}
        new = ["compute::new", "mcp::pg_new"]
        for stream in ("stdout", "stderr"):
            quiet = patch.object(sys, stream, io.StringIO())
            quiet.start()
            self.addCleanup(quiet.stop)
        # Another ignored test is not this check's subject.
        self.assertEqual(check_code_mode_tests.main(database, run(new, ["db::old"])), 0)
        for feature, ignored in (([], []), (new, ["mcp::pg_new"])):
            with self.subTest(feature=feature, ignored=ignored):
                self.assertEqual(
                    check_code_mode_tests.main(database, run(feature, ignored)), 1
                )
        for overrides in (
            {"without": []},
            {"skipped": ["legacy::only"]},
            {"default": ["legacy::only"]},
            {"default": new + ["unexpected"]},
        ):
            with self.subTest(overrides=overrides):
                self.assertEqual(check_code_mode_tests.main(database, run(new, [], **overrides)), 1)
        # Without a database the PostgreSQL tests would return early or be ignored.
        self.assertEqual(check_code_mode_tests.main({}, run(new, [])), 1)
        failing = Mock(side_effect=subprocess.CalledProcessError(101, "cargo"))
        self.assertEqual(check_code_mode_tests.main(database, failing), 1)
        for output in ("", "a: test\n", "a: test\n\n2 tests, 0 benchmarks\n"):
            with self.subTest(output=output), self.assertRaises(ValueError):
                check_code_mode_tests.names(output)
        self.assertEqual(
            check_code_mode_tests.names("a: test\n\n1 test, 0 benchmarks\n"), {"a"}
        )

    def test_postgres_readiness_waits_for_tcp(self):
        # The image starts a temporary socket-only server during initialization.
        workflow = (ROOT / ".github/workflows/server-ci.yml").read_text(encoding="utf-8")
        with self.subTest(path="server-ci.yml"):
            self.assertEqual(
                re.findall(r'--health-cmd "pg_isready (.+)"', workflow),
                ["-h 127.0.0.1 -U platform_test", "-h 127.0.0.1 -U munarium"],
            )
        for path, command in (
            ("validation-tiers.ps1", "'pg_isready','-h','127.0.0.1','-U','munarium'"),
            ("compat/compat_local.py", '"pg_isready", "-h", "127.0.0.1", "-U", "munarium"'),
        ):
            with self.subTest(path=path):
                source = (ROOT / "server/tools" / path).read_text(encoding="utf-8")
                self.assertEqual(source.count(command), 1)

    def test_ci_pin_checkout_matches_the_tracked_pin(self):
        # The second Matrix checkout must be the exact publisher revision the
        # generated pin names, and the audited extraction stays the input of
        # check_matrix_contract.py.
        revision = tracked_values()["publisher_revision"]
        self.assertRegex(revision, r"^[0-9a-f]{40}$")
        workflow = (ROOT / ".github/workflows/server-ci.yml").read_text(encoding="utf-8")
        checkouts = re.findall(
            r"^          repository: iokaio/munarium-matrix\n"
            r"          ref: ([0-9a-f]{40}) #.*\n"
            r"          path: (\S+)\n"
            r"          persist-credentials: false\n",
            workflow,
            re.MULTILINE,
        )
        self.assertEqual(
            checkouts,
            [
                ("2203173e863931873ed8af0e69d272f58f64021d", "munarium-matrix"),
                (revision, PIN_CHECKOUT),
            ],
        )
        self.assertEqual(
            re.findall(r"^      MUNARIUM_MATRIX_PIN_ROOT: (.+)$", workflow, re.MULTILINE),
            ["${{ github.workspace }}/" + PIN_CHECKOUT],
        )
        # One root for each checker: nothing redirects check_matrix_contract.py.
        self.assertNotIn("MUNARIUM_MATRIX_ROOT", workflow)

    def test_matrix_management_checker_rejects_missing_routes_and_response_fields(self):
        source = CLIENT.read_text(encoding="utf-8")
        dto = DTO.read_text(encoding="utf-8")
        row = {
            "type": "object",
            "properties": {
                "queue": {"type": "string"},
                "state": {"type": "string"},
                "count": {"type": "integer"},
                "oldest_age_seconds": {"type": ["integer", "null"]},
            },
        }
        props = row["properties"]
        schema = {
            "type": "object",
            "properties": {
                "queues": {"type": "array", "items": {"$ref": "#/components/schemas/QueueDepthRow"}}
            },
        }
        doc = {
            "components": {"schemas": {"QueueDepthRow": row}},
            "paths": {
                "/v1/reports/queues": {"get": {"responses": {"200": {
                    "content": {"application/json": {"schema": schema}}
                }}}}
            },
        }
        baseline = list(management_errors(doc, source, dto))
        self.assertIn("GET /v1/whoami: operation missing", baseline)
        self.assertFalse(any(item.startswith("GET /v1/reports/queues") for item in baseline))
        for field, replacement, expected in (
            ("count", {"type": "number"}, "count: expected integer, found number"),
            ("count", {"type": ["integer", "null"]}, "count: null is not accepted by i64"),
            ("state", {"type": "boolean"}, "state: expected string, found boolean"),
            ("oldest_age_seconds", {"anyOf": [{"type": "string"}, {"type": "null"}]},
             "oldest_age_seconds: expected integer, found string"),
        ):
            with self.subTest(field=field, replacement=replacement):
                with patch.dict(props, {field: replacement}):
                    self.assertIn(
                        f"GET /v1/reports/queues.queues[].{expected}",
                        list(management_errors(doc, source, dto)),
                    )
        for compatible in ({"type": "integer"}, {"oneOf": [{"type": "integer"}, {"type": "null"}]}):
            with patch.dict(props, {"oldest_age_seconds": compatible}):
                self.assertFalse(any(
                    item.startswith("GET /v1/reports/queues")
                    for item in management_errors(doc, source, dto)
                ))
        del props["count"]
        self.assertIn(
            "GET /v1/reports/queues.queues[].count: field missing",
            list(management_errors(doc, source, dto)),
        )

    def test_matrix_management_checker_requires_drift_asset_kind(self):
        route = "/v1/reports/drift"
        label = f"GET {route}.assets[].kind"
        properties = {
            "asset_ref": {"type": "string"},
            "applied_at": {"type": "string"},
            "request_id": {"type": ["string", "null"]},
            "kind": {"type": ["string", "null"]},
        }
        schema = {
            "type": "object",
            "properties": {
                "assets": {"type": "array", "items": {"type": "object", "properties": properties}},
            },
        }
        doc = {"paths": {route: {"get": {"responses": {"200": {
            "content": {"application/json": {"schema": schema}}
        }}}}}}
        source = CLIENT.read_text(encoding="utf-8")
        dto = DTO.read_text(encoding="utf-8")
        self.assertFalse(any(item.startswith(f"GET {route}") for item in management_errors(doc, source, dto)))
        with patch.dict(properties, {"kind": {"type": ["integer", "null"]}}):
            self.assertIn(f"{label}: expected string, found integer", list(management_errors(doc, source, dto)))
        del properties["kind"]
        self.assertIn(f"{label}: field missing", list(management_errors(doc, source, dto)))

    def test_matrix_management_checker_rejects_reset_pass_type_drift(self):
        route = "/v1/document-sources/{name}/reset-pass"
        principal = {
            "type": "object",
            "properties": {
                **{key: {"type": "string"} for key in (
                    "tenant", "issuer", "subject", "display_name", "actor", "via"
                )},
                "roles": {"type": "array", "items": {"type": "string"}},
                "operator": {"type": "boolean"},
                "auth_disabled": {"type": "boolean"},
            },
        }
        schema = {
            "type": "object",
            "properties": {
                "assetRef": {"type": "string"},
                "reset": {"type": "boolean"},
                "principal": principal,
            },
        }
        parameters = [
            {"name": name, "in": "query"}
            for name in ("expectedAssetRef", "expectedEnumerationId")
        ]
        doc = {"paths": {route: {"post": {
            "parameters": parameters,
            "responses": {"200": {"content": {"application/json": {"schema": schema}}}},
        }}}}
        source = CLIENT.read_text(encoding="utf-8")
        dto = DTO.read_text(encoding="utf-8")
        self.assertFalse(any(
            item.startswith(f"POST {route}") for item in management_errors(doc, source, dto)
        ))
        previous_dto = dto.replace("pub reset: bool,", "pub reset: u64,")
        self.assertIn(
            f"POST {route}.reset: expected integer, found boolean",
            list(management_errors(doc, source, previous_dto)),
        )
        parameters.pop()
        self.assertIn(
            f"POST {route}: missing query parameters expectedEnumerationId",
            list(management_errors(doc, source, dto)),
        )

    def test_configured_pin_root_never_falls_back(self):
        fallback = self.root / "munarium-matrix"
        (fallback / "contract").mkdir(parents=True)
        (fallback / "contract/publish.py").write_text("", encoding="utf-8")
        with patch.dict(os.environ, {"MUNARIUM_MATRIX_ROOT": str(fallback)}):
            os.environ.pop("MUNARIUM_MATRIX_PIN_ROOT", None)
            self.assertEqual(pin_matrix_root(), fallback.resolve())
            os.environ["MUNARIUM_MATRIX_PIN_ROOT"] = str(self.root / "absent")
            with self.assertRaises(FileNotFoundError):
                pin_matrix_root()

    @unittest.skipUnless(shutil.which("git"), "Git unavailable")
    def test_matrix_pin_check_refuses_an_unpinned_revision(self):
        # A clean Matrix checkout at any revision other than the pinned one
        # fails before its publisher runs, even a publisher that always passes.
        matrix = self.root / "matrix"
        (matrix / "contract").mkdir(parents=True)
        (matrix / "contract/publish.py").write_text(
            "import sys\nsys.exit(0)\n", encoding="utf-8"
        )
        env = git_fixture(matrix)
        env["MUNARIUM_MATRIX_PIN_ROOT"] = str(matrix)
        result = subprocess.run(
            [sys.executable, "tools/matrix_pin.py", "--check"],
            cwd=ROOT / "server", env=env, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("not the pinned publisher", result.stderr)
        self.assertIn(tracked_values()["publisher_revision"], result.stderr)
        self.assertTrue(PIN_RS.is_file())

    @unittest.skipUnless(shutil.which("git"), "Git unavailable")
    def test_a_git_fixture_leaves_the_callers_repository_untouched(self):
        def repository(name):
            (self.root / name / "contract").mkdir(parents=True)
            (self.root / name / "contract/file").write_text(name, encoding="utf-8")
            return self.root / name

        def contents(root):
            return {path.relative_to(root): path.read_bytes() for path in root.rglob("*") if path.is_file()}

        caller = repository("caller")
        git_fixture(caller)
        before = contents(caller)
        self.assertIn(Path(".git/config"), before)
        # As in a linked worktree, the files are not beside the repository.
        # `git init` then writes their place into the repository's config.
        settings = {"GIT_DIR": str(caller / ".git"), "GIT_WORK_TREE": str(repository("files"))}
        with patch.dict(os.environ, settings):
            fixture = repository("fixture")
            env = git_fixture(fixture)
        self.assertEqual(contents(caller), before)
        self.assertTrue(settings.keys().isdisjoint(env))
        committed = subprocess.run(
            ["git", "show", "HEAD:contract/file"], cwd=fixture, env=env, check=True, capture_output=True, text=True,
        )
        self.assertEqual(committed.stdout, "fixture")

    @unittest.skipUnless(shutil.which("pwsh"), "PowerShell 7 unavailable")
    def test_local_adapter_retains_commands_and_failure(self):
        fixture = test_validation.RunnerTests()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        catalog = self.root / "catalog.json"
        catalog.write_text(
            json.dumps(
                {
                    "schema_version": 1,
                    "steps": [
                        {
                            "id": "one",
                            "required": True,
                            "cwd": ".",
                            "prerequisites": ["pwsh"],
                            "depends_on": [],
                            "commands": [
                                ["pwsh", "-NoProfile", "-Command", "exit 7"],
                                ["pwsh", "-NoProfile", "-Command", "exit 0"],
                            ],
                        },
                        {
                            "id": "two",
                            "required": True,
                            "cwd": ".",
                            "prerequisites": ["pwsh"],
                            "depends_on": ["one"],
                            "commands": [["pwsh", "-NoProfile", "-Command", "exit 0"]],
                        },
                        {
                            "id": "three",
                            "required": True,
                            "cwd": ".",
                            "prerequisites": ["pwsh"],
                            "depends_on": [],
                            "commands": [["pwsh", "-NoProfile", "-Command", "exit 0"]],
                        },
                    ],
                }
            ),
            encoding="utf-8",
        )
        helper = str(ROOT / "server/tools/gate-catalog.ps1").replace("'", "''")
        catalog_path = str(catalog).replace("'", "''")
        receipt = fixture.run_fixture(
            f". '{helper}'\n$script:GateCatalogPath = '{catalog_path}'\nAdd-CatalogSteps @('one','two','three')",
            1,
            "native_exit",
        )
        one, two, three = receipt["steps"]
        self.assertEqual(len(one["commands"]), 1)
        self.assertEqual(one["commands"][0]["exit_code"], 7)
        self.assertEqual(two["reason"], "dependency_not_passed")
        self.assertEqual(three["outcome"], "passed")

    def tree_runner(self, inject=None):
        table = CrateTableTests()
        table.setUp()
        page = self.root / CRATE_TABLE
        page.parent.mkdir(parents=True, exist_ok=True)
        page.write_text(table.text, encoding="utf-8")
        table.server = self.root / "server"

        def run(argv, **kwargs):
            self.assertTrue(kwargs["check"])
            if argv[1] == "metadata":
                self.assertIn("--locked", argv)
                self.assertIn("--all-features", argv)
                edges = [inject[1:]] if inject and inject[0] == "metadata" else []
                output = json.dumps(table.metadata(*edges))
                return subprocess.CompletedProcess(argv, 0, output)
            crate = argv[argv.index("-p") + 1]
            if crate == "munarium-api-types":
                self.assertIn("--all-features", argv)
            output = f"{crate} v1.0.0\nserde v1.0.0\n"
            if inject and inject[0] == crate:
                output += f"{inject[1]} v1.0.0\n"
            return subprocess.CompletedProcess(argv, 0, output)

        return run

    def test_valid_boundaries(self):
        for kind in ("crates", "datastore"):
            boundaries(kind, self.root, self.tree_runner())

    def test_each_boundary_rejects_forbidden_dependency(self):
        # Independent examples for every boundary, including the DTO allowlist.
        for crate, banned in (
            ("munarium-core", "sqlx"),
            ("munarium-access", "axum"),
            ("munarium-providers", "munarium-store-mem"),
            ("munarium-api-types", "munarium-core"),
            ("munarium-datastore", "tonic"),
        ):
            with self.subTest(crate=crate), self.assertRaises(ValueError):
                boundaries(
                    "datastore" if crate == "munarium-datastore" else "crates",
                    self.root,
                    self.tree_runner((crate, banned)),
                )

    def test_crate_gate_compares_the_table_with_cargo_metadata(self):
        edge = ("metadata", "munarium-store-pg", "munarium-api-types")
        with self.assertRaisesRegex(ValueError, "munarium-store-pg: reaches forbidden"):
            boundaries("crates", self.root, self.tree_runner(edge))

    def test_failed_resolution_is_not_clean_graph(self):
        runner = Mock(side_effect=subprocess.CalledProcessError(42, ["cargo", "tree"]))
        with self.assertRaises(subprocess.CalledProcessError):
            boundaries("crates", self.root, runner)

    def test_empty_and_malformed_graphs(self):
        for output in ("", "\n", "error: failed", "other v1.0.0\n"):
            with self.assertRaises(ValueError):
                dependency_names(output, "munarium-core")

    def test_retrieval_nested_violation_and_composition_root(self):
        source = self.root / "server/src/munarium-server/src"
        (source / "nested").mkdir(parents=True)
        (source / "state.rs").write_text("use munarium_retrieval_pg::PgRetrieval;")
        nested = source / "nested/handler.rs"
        nested.write_text("use munarium_retrieval::Retrieval;")
        boundaries("retrieval", self.root)
        nested.write_text("use munarium_retrieval_pg::PgRetrieval;")
        with self.assertRaises(ValueError):
            boundaries("retrieval", self.root)

    def test_migration_controls(self):
        source = self.root / "server/src/munarium-store-pg/migrations/nested"
        source.mkdir(parents=True)
        path = source / "001.sql"
        path.write_text("CREATE TABLE example (id BIGINT);")
        boundaries("migrations", self.root)
        for ddl in (
            "DROP TABLE example;",
            "  alter table example drop column id;",
            "DROP COLUMN id;",
            "ALTER TABLE example\n    DROP id;",
            "ALTER TABLE example\n    DROP CONSTRAINT IF EXISTS example_kind;",
            "ALTER TABLE example DROP CONSTRAINT example_kind;\n"
            "ALTER TABLE other ADD CONSTRAINT example_kind CHECK (true);",
            "ALTER TABLE example DROP CONSTRAINT example_kind;\n"
            "ALTER TABLE example ADD CONSTRAINT k CHECK (true);\n"
            "ALTER TABLE example DROP COLUMN id;",
        ):
            path.write_text(ddl)
            with self.assertRaises(ValueError, msg=ddl):
                boundaries("migrations", self.root)

    def test_migration_allows_replaced_constraint(self):
        source = self.root / "server/src/munarium-store-pg/migrations"
        source.mkdir(parents=True)
        (source / "001.sql").write_text(
            "ALTER TABLE example\n"
            "    DROP CONSTRAINT IF EXISTS example_kind;\n"
            "ALTER TABLE IF EXISTS ONLY example\n"
            "    ADD CONSTRAINT example_kind CHECK (kind IN ('a', 'b'));"
        )
        boundaries("migrations", self.root)

    def test_migration_allows_multiple_check_replacements_in_one_alter(self):
        sql = """
            ALTER TABLE example
                DROP CONSTRAINT size_check,
                ADD CONSTRAINT size_check CHECK (octet_length(payload) <= 134217728),
                DROP CONSTRAINT kind_check,
                ADD CONSTRAINT kind_check CHECK (kind IN ('a', 'b'));
        """
        self.assertFalse(destructive_ddl(sql))
        self.assertFalse(destructive_ddl("DO $$ BEGIN " + sql + " END $$;"))

    def test_migration_checks_each_drop_and_its_replacement(self):
        drop = "ALTER TABLE t DROP CONSTRAINT c"
        check = "ADD CONSTRAINT c CHECK (a IN (1, 2))"
        for sql in (
            "ALTER TABLE t ADD COLUMN a TEXT, DROP COLUMN b;",
            "ALTER TABLE t ADD COLUMN a TEXT, DROP b;",
            "ALTER TABLE t ADD COLUMN a TEXT, ALTER COLUMN b DROP NOT NULL;",
            f"{drop}; SELECT 1 AS \"; ALTER TABLE t {check};\";",
            f"{drop}; /* outer /* inner */ ALTER TABLE t {check}; */",
            f"{drop}, ADD CONSTRAINT other CHECK (true);",
            f"{drop}, ADD CONSTRAINT c UNIQUE (a);",
            f"{drop}, ADD CONSTRAINT c PRIMARY KEY (a);",
            f"{drop}, ADD CONSTRAINT c FOREIGN KEY (a) REFERENCES t (a);",
            f"{drop}, ADD CONSTRAINT c EXCLUDE (a WITH =);",
            f"ALTER TABLE t DROP CONSTRAINT IF EXISTS c, {check};",
            f"{drop}, DROP CONSTRAINT d, {check}, ADD CONSTRAINT d CHECK (true);",
            f"{drop}, ADD COLUMN b TEXT, {check};",
            f"{drop}, {check} NOT VALID;",
            'ALTER TABLE t DROP CONSTRAINT "c", ADD CONSTRAINT "c" CHECK (true);',
            f"{drop}, {check}; ALTER TABLE other DROP CONSTRAINT c;",
            f"{drop}, {check}; DROP TABLE other;",
            "ALTER TABLE t ADD COLUMN a TEXT, DROP CONSTRAINT c;",
            f"{drop}; ALTER TABLE other {check};",
            f"{drop}; ALTER TABLE t ADD CONSTRAINT other CHECK (true);",
            f"{drop}; ALTER TABLE t ADD CONSTRAINT c UNIQUE (a);",
            f"{drop}; -- ALTER TABLE t {check};",
            f"{drop}; /* ALTER TABLE t {check}; */",
            f"{drop}; SELECT 'ALTER TABLE t {check};';",
            f"{drop}; SELECT $tag$ALTER TABLE t {check};$tag$;",
            f"{drop}, {check}, DROP COLUMN b;",
            f"{drop}, DROP CONSTRAINT d, {check};",
            f"{drop}; ALTER TABLE t DROP CONSTRAINT d; ALTER TABLE t {check};",
            "DO LANGUAGE plpgsql $$ BEGIN ALTER TABLE t DROP COLUMN a; END $$;",
            "DO /* c */ $$ BEGIN ALTER TABLE t DROP COLUMN a; END $$;",
            "DO 'BEGIN ALTER TABLE t DROP COLUMN a; END';",
            "DO $$ BEGIN EXECUTE 'ALTER TABLE t DROP COLUMN a'; END $$;",
            "DO $$ BEGIN EXECUTE format('ALTER TABLE %I DROP COLUMN a', x); END $$;",
            "CREATE FUNCTION f() RETURNS void AS $$ BEGIN ALTER TABLE t DROP COLUMN a; "
            "END $$ LANGUAGE plpgsql; SELECT f();",
            r"SELECT E'it\'s'; ALTER TABLE t DROP COLUMN a; SELECT 'x';",
            "SELECT $q$DROP TABLE t$q$;",
            "SELECT 'ALTER TABLE t DROP a';",
            r"SELECT E'it\'s';",
            f"DO $$ BEGIN {drop}; END $$;",
        ):
            with self.subTest(sql=sql):
                self.assertTrue(destructive_ddl(sql))

    def test_missing_source_is_not_success(self):
        for kind in ("retrieval", "migrations"):
            with self.assertRaises(ValueError):
                boundaries(kind, self.root)

    def test_agent_guidance_is_agents_md_only(self):
        check_agent_guidance(ROOT)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.assertRaises(ValueError):
                check_agent_guidance(root)
            (root / "AGENTS.md").write_text("guidance\n", encoding="utf-8")
            check_agent_guidance(root)
            (root / "CLAUDE.md").write_text("guidance\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                check_agent_guidance(root)

    def test_equivalence_positive_and_negative_controls(self):
        baseline = json.loads(BASELINE.read_text(encoding="utf-8"))
        workflow = (ROOT / ".github/workflows/server-ci.yml").read_text(
            encoding="utf-8"
        )
        catalog = load()
        check(workflow, catalog, baseline)
        for edit in (
            lambda c: c["steps"].pop(),
            lambda c: c["steps"][0].update(required=False),
            lambda c: c["steps"][0].update(features="weaker"),
            lambda c: c["steps"][0].update(depends_on=["format"]),
            lambda c: c["steps"][0].update(commands=[["true"]]),
            lambda c: c["boundaries"]["munarium-core"].update(banned=[]),
            # The Matrix gate keeps all three checkers, in order, with --check.
            lambda c: catalog_step(c, "contract.matrix")["commands"].pop(),
            lambda c: catalog_step(c, "contract.matrix")["commands"].pop(0),
            lambda c: catalog_step(c, "contract.matrix")["commands"].pop(1),
            lambda c: catalog_step(c, "contract.matrix")["commands"][2].__setitem__(1, "tools/matrix_pin.py"),
            lambda c: catalog_step(c, "contract.matrix")["commands"].reverse(),
            lambda c: catalog_step(c, "contract.matrix")["commands"][1].remove("--check"),
            lambda c: catalog_step(c, "contract.matrix")["commands"][1].__setitem__(2, "--write"),
            # The compat harness tests stay selected, required and exact.
            lambda c: c["steps"].remove(catalog_step(c, "compat.regression")),
            lambda c: catalog_step(c, "compat.regression").update(required=False),
            lambda c: catalog_step(c, "compat.regression").update(commands=[["true"]]),
            lambda c: catalog_step(c, "compat.regression")["commands"][0].__setitem__(5, "tools"),
            lambda c: catalog_step(c, "compat.regression")["commands"][0].__setitem__(7, "test_none.py"),
            lambda c: c["steps"].remove(catalog_step(c, "regenerate.regression")),
            lambda c: catalog_step(c, "regenerate.regression").update(required=False),
            lambda c: catalog_step(c, "regenerate.regression").update(commands=[["true"]]),
            lambda c: catalog_step(c, "regenerate.regression")["commands"][0].extend(["-k", "inventory"]),
            # A failing test program does not hide the ones after it.
            lambda c: catalog_step(c, "tests.workspace")["commands"][0].remove("--no-fail-fast"),
            lambda c: catalog_step(c, "tests.workspace")["commands"][0].append("--lib"),
            # Code Mode: the feature, the whole library, and the check before it.
            lambda c: c["steps"].remove(catalog_step(c, "tests.code-mode")),
            lambda c: catalog_step(c, "tests.code-mode").update(required=False),
            lambda c: catalog_step(c, "tests.code-mode").update(depends_on=[]),
            lambda c: catalog_step(c, "tests.code-mode").update(commands=[CODE_MODE_TESTS[:-2]]),
            lambda c: catalog_step(c, "tests.code-mode")["commands"][0].append("compute"),
            lambda c: c["steps"].remove(catalog_step(c, "tests.without-code-mode")),
            lambda c: catalog_step(c, "tests.without-code-mode").update(required=False),
            lambda c: catalog_step(c, "tests.without-code-mode").update(depends_on=[]),
            lambda c: catalog_step(c, "tests.without-code-mode").update(commands=[WITHOUT_CODE_MODE[:-1]]),
            lambda c: catalog_step(c, "tests.without-code-mode")["commands"][0].append("--lib"),
            lambda c: catalog_step(c, "tests.without-code-mode")["commands"][0].append("compute"),
            lambda c: c["steps"].remove(catalog_step(c, "clippy.without-code-mode")),
            lambda c: catalog_step(c, "clippy.without-code-mode")["commands"][0].remove("--no-default-features"),
            lambda c: catalog_step(c, "clippy.without-code-mode")["commands"].pop(),
            lambda c: c["steps"].remove(catalog_step(c, "inventory.code-mode")),
            lambda c: catalog_step(c, "inventory.code-mode").update(commands=[["true"]]),
        ):
            broken = copy.deepcopy(catalog)
            edit(broken)
            with self.assertRaises(ValueError):
                check(workflow, broken, baseline)
        runner = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER: ${{ steps.worker_runner.outputs.runner }}"
        for old, new in (
            ("mirror.gcr.io/pgvector/pgvector:", "pgvector/pgvector:"),
            ("vars.DOCKERHUB_AUTHENTICATED_PULLS == 'true'", "true"),
            ("github.actor != 'dependabot[bot]'", "true"),
            (
                "github.event.pull_request.head.repo.full_name == github.repository",
                "true",
            ),
            ("--password-stdin", "--password exposed"),
            ("toJSON(secrets.DOCKERHUB_TOKEN", "toJSON(secrets.OTHER_TOKEN"),
            ("|| '{}') }}", "|| '{\"username\":\"\",\"password\":\"\"}') }}"),
            ("docker logout docker.io", "true"),
            ("FROM mirror.gcr.io/library/", "FROM "),
            ("assert original.startswith(base)", "assert True"),
            ("ref: 3c6349835b2b7b196a839186cb8b78e02f7b5f25", "ref: main"),
            ("uses: ./.ci-cargo-deny", "run: echo skipped"),
            (
                "@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b",
                "",
            ),
            ("  workflow_dispatch: {}", "  push: {}"),
            ("  workflow_call:", "  pull_request:"),
            ("runs-on: ubuntu-latest", "runs-on: other"),
            ("contents: read", "contents: write"),
            ("permissions: {}", "permissions: write-all"),
            ("# The separate Server release workflow handles signed image publication.", "# No release workflow."),
            ("  platform-authority:\n    permissions:\n      contents: read\n", "  platform-authority:\n"),
            ("  lint-test:\n    permissions:\n      contents: read\n", "  lint-test:\n"),
            ("  embedded-datastore:\n    permissions:\n      contents: read\n", "  embedded-datastore:\n"),
            ("  cargo-deny:\n    permissions:\n      contents: read\n", "  cargo-deny:\n"),
            ("  terraform:\n    permissions:\n      contents: read\n", "  terraform:\n"),

            ("arguments: --all-features", 'arguments: ""'),
            # Code Mode tests, the worker's own job and its dependency check.
            (" tests.without-code-mode", ""),
            (" clippy.without-code-mode", ""),
            ("gate_catalog.py inventory.code-mode tests.code-mode", "gate_catalog.py tests.code-mode"),
            ("gate_catalog.py inventory.code-mode tests.code-mode", "gate_catalog.py inventory.code-mode"),
            ("  compute:\n    permissions:\n      contents: read\n", "  compute:\n"),
            ("  compute:\n    permissions:\n      contents: read\n", "  compute:\n    permissions:\n      contents: read\n      packages: write\n"),
            ("  compute:\n", "  compute:\n    if: false\n"),
            ("    timeout-minutes: 60\n", ""),
            ("        shell: bash\n        working-directory: server/compute\n", "        working-directory: server/compute\n"),
            ("cargo clippy --locked --workspace --all-targets -- -D warnings", "true"),
            ("--features worker/test-engine -- -D warnings", "-- -D warnings"),
            ("test \"$(id -u)\" -ne 0", "true"),
            ("sudo -n systemd-run --quiet --wait --pipe", "sudo -n systemd-run"),
            ("--uid=$(id -u) --gid=$(id -g)", ""),
            ("--property=NoNewPrivileges=yes", ""),
            ("--property=MemoryMax=4G", ""),
            ("--property=CPUQuota=200%", ""),
            ("--setenv=RUST_TEST_THREADS=1", ""),
            (f"worker tests with the stand-in\n        env:\n          {runner}", "worker tests with the stand-in"),
            (f"engine and worker tests with the embedded engine\n        env:\n          {runner}", "engine and worker tests with the embedded engine"),
            ('grep -Fxq "test $name ... ok" "$RUNNER_TEMP/stand-in.log"', "true"),
            *((case, "") for case in (
                "connection_budget_counts_refusals_and_rejects_oversized_membership",
                "disconnected_transfer_is_reaped_before_returning_room",
                "one_connection_one_spend_and_one_cleanup",
                "park_coalesce_expire_and_recover",
                "reject_invalid_and_mismatched_identities",
                "root_removal_stops_binds_and_closes_the_old_transport",
                "rotation_keeps_cleanup_on_original_control",
                "silent_lookup_changes_ticket_and_silent_owner_cannot_block_progress",
                "unnamed_worker_registers_on_default_queue",
                "unused_ready_expires_and_does_not_resurrect_ticket",
                "volunteer_yields_to_large_only_after_grant",
            )),
            ("cargo test --locked -p worker --features test-engine", "cargo test --locked -p worker"),
            ("^test thousand_runs ", "^test "),
            ("cargo test --locked --release -p engine -p worker", "cargo test --locked -p engine -p worker"),
            ("cargo test --locked --release -p engine -p worker", "cargo test --locked --release -p worker"),
            ("^test two_full_tables ", "^test "),
            ("-p munarium-compute-wire --features test-worker", "-p munarium-compute-wire"),
            ("^test service::cancel_releases_slot ", "^test "),
            ("cargo fmt --all --check", "true"),
            (" --cargo-target x86_64-unknown-linux-gnu", ""),
            (" --cargo-target aarch64-unknown-linux-gnu", ""),
            ("--platform linux/amd64", ""),
            ("--build-arg BUILDKIT_SYNTAX=mirror.gcr.io/docker/dockerfile:1", ""),
            ("third_party_notices.py --check --workspace compute", "third_party_notices.py --workspace compute"),
            ("--build-arg DOCKER_HUB=mirror.gcr.io", ""),
            ("run: worker/tests/image.sh munarium-compute-worker", "run: true"),
            ("-f docker-compose.code-mode.yml config --quiet", "config --quiet"),
            # Large tables: the cases, the one left out, their number, and Compose.
            ("--test trial -- large ", "--test trial -- "),
            ('-- large "full reads"', '-- large "full"'),
            ("-p engine -p worker --test trial", "-p worker --test trial"),
            ('large.log")" = 30', 'large.log")" != 0'),
            ("          -f docker-compose.code-mode-large.yml config --quiet\n", "          config --quiet\n"),
            (
                "          manifest-path: server/compute/Cargo.toml\n"
                "          arguments: --all-features --config server/deny.toml\n",
                "          manifest-path: server/Cargo.toml\n"
                "          arguments: --all-features\n",
            ),
            ("--all-features --config server/deny.toml", "--all-features"),
            ("terraform fmt -check -recursive", "true"),
            ("gate_catalog.py clippy.default", "gate_catalog.py format"),
            ("regenerate.regression format", "format"),
            ("pg_isready -h 127.0.0.1 -U platform_test", "pg_isready -U platform_test"),
            ("pg_isready -h 127.0.0.1 -U munarium", "pg_isready -U munarium"),
            ("repository: iokaio/munarium-matrix", "repository: missing/matrix"),
            # The pinned Matrix checkout, its path and the variable that selects it.
            (
                f'ref: {tracked_values()["publisher_revision"]}',
                "ref: feat/clearview",
            ),
            ("path: munarium-matrix-pin", "path: munarium-matrix-other"),
            (
                "      MUNARIUM_MATRIX_PIN_ROOT: ${{ github.workspace }}/munarium-matrix-pin\n",
                "",
            ),
            (
                "      - name: checkout pinned Matrix consumer publisher\n",
                "      - name: checkout pinned Matrix consumer publisher\n        if: false\n",
            ),
            # Advancing the audited extraction would change check_matrix_contract.py's input.
            (
                "ref: 2203173e863931873ed8af0e69d272f58f64021d",
                "ref: 67074b7692ed0e80553aba2c735a378932966a95",
            ),
            # The compat harness step stays and runs its own gate.
            ("gate_catalog.py compat.regression", "gate_catalog.py format"),
            (
                "      - name: compat harness unit tests\n"
                "        run: python3 tools/gate_catalog.py compat.regression\n",
                "",
            ),
            # 1.6.0 (S-23): the live conformance steps keep running, each with
            # the explicit plaintext opt-out, against the same binaries.
            (
                "          MUNARIUM_TLS=disabled \\\n"
                "          MUNARIUM_HTTP_ADDR=127.0.0.1:18080",
                "          MUNARIUM_HTTP_ADDR=127.0.0.1:18080",
            ),
            ('COMMON="MUNARIUM_TLS=disabled ', 'COMMON="'),
            ("--platform http://127.0.0.1:18081", "--platform https://127.0.0.1:18081"),
            ("--http http://127.0.0.1:18080 --grpc", "--http http://127.0.0.1:18081 --grpc"),
            ('cargo +"$MSRV" test', "cargo test"),
            ("      DOCKERHUB_USERNAME:\n        required: false", ""),
            ("      DOCKERHUB_TOKEN:\n        required: false", ""),
            ("  platform-authority:\n", "  platform-authority:\n    if: false\n"),
            (
                "cargo test --locked -p munarium-store-mem --test platform_authority",
                "true",
            ),
            (
                "cargo test --locked -p munarium-store-pg --test platform_authority -- --ignored",
                "cargo test --locked -p munarium-store-pg --test platform_authority",
            ),
            ("cargo test --locked -p munarium-server platform_api", "true"),
            (
                "cargo test --locked -p munarium-core -p munarium-store-mem --test platform_actions",
                "true",
            ),
            (
                "cargo test --locked -p munarium-store-pg --test platform_actions -- --ignored",
                "cargo test --locked -p munarium-store-pg --test platform_actions",
            ),
            (
                "python -m pytest tests/test_platform_authority_live.py tests/test_platform_actions_live.py -q",
                "python -m pytest tests/test_platform_actions_live.py -q",
            ),
            (
                "python -m pytest tests/test_platform_authority_live.py tests/test_platform_actions_live.py -q",
                "python -m pytest tests/test_platform_authority_live.py -q",
            ),
        ):
            self.assertIn(old, workflow)
            with self.assertRaises(ValueError):
                check(workflow.replace(old, new, 1), catalog, baseline)

    def test_ci_postgres_services_keep_the_reviewed_image(self):
        # Both routes keep identical bytes. Only opted-in trusted runs may
        # attach credentials; forks and Dependabot retain the public mirror.
        image = (
            "pgvector/pgvector:pg16@sha256:"
            "ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b"
        )
        condition = (
            "vars.DOCKERHUB_AUTHENTICATED_PULLS == 'true' && "
            "github.actor != 'dependabot[bot]' && "
            "(github.event_name != 'pull_request' || "
            "github.event.pull_request.head.repo.full_name == github.repository)"
        )
        expression = (
            "${{ " + condition + " && '" + image + "' || 'mirror.gcr.io/" + image + "' }}"
        )
        for name, count in (("server-ci.yml", 2), ("clients-ci.yml", 1)):
            workflow = (ROOT / ".github/workflows" / name).read_text(encoding="utf-8")
            self.assertEqual(
                re.findall(r"^        image: (.+)$", workflow, re.MULTILINE),
                [expression] * count,
                name,
            )
            # GitHub requires nonempty values when credential keys exist.
            # The public route must produce an empty mapping, not empty values.
            credential = (
                "${{ fromJSON(" + condition
                + " && format('{{\"username\":{0},\"password\":{1}}}', "
                + "toJSON(secrets.DOCKERHUB_USERNAME || 'missing-dockerhub-username'), "
                + "toJSON(secrets.DOCKERHUB_TOKEN || 'missing-dockerhub-token')) || '{}') }}"
            )
            self.assertEqual(
                re.findall(r"^        credentials: >-\n          (.+)$", workflow, re.MULTILINE),
                [credential] * count,
                name,
            )
            self.assertNotRegex(workflow, r"(?m)^          (username|password):")

    def test_cargo_deny_registry_selection_preserves_the_pinned_action(self):
        workflow = (ROOT / ".github/workflows/server-ci.yml").read_text(encoding="utf-8")
        code = textwrap.dedent(
            workflow.split("          python3 - <<'PY'\n", 1)[1].split("          PY\n", 1)[0]
        )
        path = self.root / ".ci-cargo-deny/Dockerfile"
        path.parent.mkdir()
        original = (
            "FROM rust:1.85.0-alpine3.20@sha256:"
            "f0cef6c65992995b1c7816cb667de95799852e3fbed9d06f95855cbc512a0fd0\n"
            "RUN echo fixture\n"
        )
        for authenticated in ("true", "false", ""):
            path.write_text(original, encoding="utf-8")
            result = subprocess.run(
                [sys.executable, "-c", code], cwd=self.root, capture_output=True,
                env={**os.environ, "DOCKERHUB_AUTHENTICATED": authenticated},
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            expected = original if authenticated == "true" else original.replace(
                "FROM ", "FROM mirror.gcr.io/library/", 1
            )
            self.assertEqual(path.read_text(encoding="utf-8"), expected)
        path.write_text("FROM rust:latest\n", encoding="utf-8")
        result = subprocess.run(
            [sys.executable, "-c", code], cwd=self.root, capture_output=True,
            env={**os.environ, "DOCKERHUB_AUTHENTICATED": "true"},
        )
        self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
