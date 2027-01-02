# SPDX-License-Identifier: Apache-2.0
"""Rendering checks for the Server Helm chart's replica count (SCALE-1),
optional builder group (SCALE-2), optional compute worker and temporary disk.

Each case renders the chart with `helm template` and inspects the deployment.
They cover the bare chart, the production profile, legacy values (including
keys absent as under `helm upgrade --reuse-values`), an explicit and an
intentionally mismatched integer, invalid values, and the platform-v1 shape.
The builder cases cover the disabled default, a group kept out of every
Service and route, the shared environment and role settings, the replica
count across both groups, the drain bound and staging volumes. When the
`v1.4.0` tag is reachable, legacy values must also render byte for byte as
the v1.4.0 chart renders them, apart from the 1.6.0 transport change: with
the explicit opt-out `tls.enabled=false`, the only differences are the
`MUNARIUM_TLS=disabled` entry, dropped capabilities, temporary disk,
replica count and gateway routes. Each has its own checks. The Restricted
cases hold every pod of the chart against the Pod Security Standard of that
name. The TLS cases cover the 1.6.0 default (the
certificate Secret, the probes' scheme, the group-readable key, the gateway's
backend verification), values without a `tls` key, and the opt-out. The
compute worker cases cover the disabled default, what the worker's pod gets
and does not get, Server's four settings, and the smallest amounts. The
temporary disk cases cover a writable /tmp in every Server pod and its budget.
The scaling cases cover the serving pods' resources, autoscaler, disruption
budget and spread. Two of them answer helm from a small local stand-in for the
Kubernetes API, because helm renders notes and looks up objects only there.

Limits: this proves what the chart renders, not what a cluster does with it.
Startup guards, effective provider shares, surge, rollback, and adding and
draining a builder with work in flight need a cluster (scale-out.md,
SCALE-1-T1 and SCALE-2-T1). The cases skip when `helm` is not installed.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
import unittest
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CHART = ROOT / "server/deploy/helm/munarium"
PRODUCTION = CHART / "values-production.yaml"
HELM = shutil.which("helm")
BASE = ["--set", "image.repository=example.invalid/munarium"]


def render(*args: str, chart: Path = CHART) -> subprocess.CompletedProcess:
    return subprocess.run(
        [HELM, "template", "munarium", str(chart), "--namespace", "munarium", *BASE, *args],
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )


def deployment(*args: str) -> str:
    out = render(*args, "--show-only", "templates/deployment.yaml")
    if out.returncode != 0:
        raise AssertionError(out.stderr)
    # Helm orders documents by kind, so find the Deployment by its kind.
    docs = [d for d in out.stdout.split("\n---\n") if "\nkind: Deployment\n" in d]
    if len(docs) != 1:
        raise AssertionError(f"expected one Deployment, got {len(docs)}:\n{out.stdout}")
    return docs[0]


def documents(*args: str) -> list[str]:
    out = render(*args)
    if out.returncode != 0:
        raise AssertionError(out.stderr)
    return [d for d in out.stdout.split("\n---\n") if "\nkind: " in "\n" + d]


def named(docs: list[str], kind: str, name: str) -> str | None:
    found = [d for d in docs if f"\nkind: {kind}\n" in "\n" + d and f"\n  name: {name}\n" in d]
    if len(found) > 1:
        raise AssertionError(f"{len(found)} {kind}/{name} documents")
    return found[0] if found else None


def env_lines(doc: str) -> list[str]:
    """The container's env entries as rendered text, comments dropped."""
    block = doc.split("\n          env:\n", 1)[1]
    lines = []
    for line in block.splitlines():
        if not line.startswith("            "):
            break
        if line.strip().startswith("#"):
            continue
        lines.append(line.strip())
    return lines


def replica_env(doc: str) -> list[str]:
    return re.findall(r"name: MUNARIUM_REPLICA_COUNT, value: \"([^\"]*)\"", doc)


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class McpPolicyTests(unittest.TestCase):
    def test_both_groups_mount_one_policy_and_roll_on_policy_changes(self):
        base = ["--set", "builder.enabled=true", "--set", "builder.staging.sizeLimit=1Gi"]
        self.assertIsNone(named(documents(*base), "ConfigMap", "munarium-mcp-generation-policy"))
        digests = set()
        for ratio in (3, 4):
            docs = documents(
                *base, "--set", "mcp.generationPolicy.version=1",
                "--set", f"mcp.generationPolicy.model_bytes_per_token.fixture={ratio}"
            )
            config = named(docs, "ConfigMap", "munarium-mcp-generation-policy")
            self.assertIsNotNone(config)
            policy = json.loads(re.search(r"^  policy.json: (.*)$", config, re.M)[1])
            self.assertEqual(json.loads(policy)["model_bytes_per_token"], {"fixture": ratio})
            checksum = hashlib.sha256(policy.encode()).hexdigest()
            digests.add(checksum)
            for app in ("munarium-server", "munarium-builder"):
                deployment_doc = named(docs, "Deployment", app)
                self.assertIn(f'checksum/mcp-generation-policy: "{checksum}"', deployment_doc)
                self.assertIn("name: munarium-mcp-generation-policy", deployment_doc)
                self.assertIn("mountPath: /etc/munarium/mcp-generation, readOnly: true", deployment_doc)
                self.assertIn("value: /etc/munarium/mcp-generation/policy.json", deployment_doc)
            self.assertIn("emptyDir: { sizeLimit:", named(docs, "Deployment", "munarium-builder"))
        self.assertEqual(len(digests), 2)


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class ProviderReplicaCountTests(unittest.TestCase):
    def test_the_chart_always_states_the_number_of_processes(self):
        doc = deployment()
        self.assertIn("replicas: 2", doc)
        self.assertEqual(replica_env(doc), ["2"])
        self.assertNotIn("strategy:", doc)
        self.assertEqual(replica_env(deployment("--set", "replicas=3")), ["3"])
        self.assertEqual(replica_env(deployment("--set", "replicas=0")), ["1"])
        self.assertEqual(replica_env(deployment("-f", str(PRODUCTION))), ["6"])

    def test_keys_absent_under_reuse_values_read_as_auto(self):
        # `--reuse-values` from a v1.4 release carries the v1.4 chart's values,
        # which have neither key. Null deletes the new defaults the same way.
        for count in (["--set", "providerReplicaCount=null"], ["--set-string", "providerReplicaCount="],
                      ["--set", "providerReplicaCount=auto"]):
            doc = deployment(*count, "--set", "strategy=null")
            self.assertEqual(replica_env(doc), ["2"])
            self.assertNotIn("strategy:", doc)

    def test_explicit_and_mismatched_integers_render_verbatim(self):
        self.assertEqual(replica_env(deployment("--set", "providerReplicaCount=2")), ["2"])
        mismatch = deployment("--set", "providerReplicaCount=4", "--set", "replicas=3")
        self.assertIn("replicas: 3", mismatch)
        self.assertEqual(replica_env(mismatch), ["4"])
        self.assertEqual(replica_env(deployment("--set-string", "providerReplicaCount=3")), ["3"])
        with tempfile.TemporaryDirectory() as tmp:
            values = Path(tmp) / "values.yaml"
            values.write_text("providerReplicaCount: 5\n", encoding="utf-8")
            self.assertEqual(replica_env(deployment("-f", str(values))), ["5"])

    def test_invalid_counts_fail_the_render(self):
        for args in (
            ["--set", "providerReplicaCount=0"],
            ["--set", "providerReplicaCount=-1"],
            ["--set", "providerReplicaCount=1.5"],
            ["--set", "providerReplicaCount=true"],
            ["--set-string", "providerReplicaCount=two"],
            ["--set-string", "providerReplicaCount=Auto"],
        ):
            out = render(*args)
            self.assertNotEqual(out.returncode, 0, args)
            self.assertIn("providerReplicaCount must be omitted", out.stderr, args)

    def test_platform_v1_shape_is_one_process_without_overlap(self):
        doc = deployment(
            "--set", "replicas=1",
            "--set", "providerReplicaCount=1",
            "--set", "strategy.type=Recreate",
        )
        self.assertIn("replicas: 1", doc)
        self.assertEqual(replica_env(doc), ["1"])
        self.assertRegex(doc, r"strategy:\n\s+type: Recreate")

    def test_bounded_surge_renders_verbatim(self):
        doc = deployment(
            "-f", str(PRODUCTION),
            "--set", "strategy.rollingUpdate.maxSurge=0",
            "--set", "strategy.rollingUpdate.maxUnavailable=1",
        )
        self.assertRegex(doc, r"strategy:\n\s+rollingUpdate:\n\s+maxSurge: 0\n\s+maxUnavailable: 1")


ROLE_ENV = [
    "- { name: MUNARIUM_DATASTORE_BUILDER, value: enabled }",
    "- { name: MUNARIUM_DEPLOYMENT_PLANE, value: builder }",
    "- { name: MUNARIUM_GRPC_ADDR, value: disabled }",
    '- { name: MUNARIUM_SHUTDOWN_GRACE_SECS, value: "20" }',
]
SERVER_DISK = '- { name: MUNARIUM_DOWNLOAD_DISK_BYTES, value: "17179869184" }'
BUILDER = ["--set", "builder.enabled=true"]


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class DatabaseAddressTests(unittest.TestCase):
    def test_a_pooler_takes_the_requests_and_the_cluster_keeps_the_migrations(self):
        cluster = "secretKeyRef: { name: munarium-cell-a-app, key: uri }"

        def addresses(*args: str) -> list[tuple[str, dict[str, str]]]:
            """For each Server group and the migrate job, its name, database settings and their Secrets."""
            docs = [d for d in documents("--set", "builder.enabled=true", *args)
                    if "name: MUNARIUM_DATABASE_URL" in d]
            pair = re.compile(r"- name: (MUNARIUM_(?:DATABASE_\w+|REPLICA_URL))\n\s+valueFrom:\n\s+(.*\})")
            found = [(re.search(r"^  name: (.+)$", d, re.MULTILINE)[1], dict(pair.findall(d))) for d in docs]
            return sorted(found, key=lambda one: one[0])

        names = ["munarium-builder", "munarium-migrate", "munarium-server"]

        for plain in ([], ["--set", "database=null"]):
            self.assertEqual(addresses(*plain), [(name, {"MUNARIUM_DATABASE_URL": cluster}) for name in names])
        pooled = addresses("--set", "database.poolerSecretName=bouncer,database.poolerSecretKey=url")
        self.assertEqual(pooled, [(name, {
            "MUNARIUM_DATABASE_URL": 'secretKeyRef: { name: "bouncer", key: "url" }',
            "MUNARIUM_DATABASE_DIRECT_URL": cluster,
        }) for name in names])

    def test_only_the_api_group_gets_the_standby_settings(self):
        for pooler in ("", "bouncer"):
            with self.subTest(pooler=pooler):
                docs = documents(*SearchServerTests.ON, *BUILDER, "--set",
                                 f"database.poolerSecretName={pooler},database.replicaSecretName=reader,"
                                 "database.replicaSecretKey=readonly,database.replicaMaxConns=12,"
                                 "database.replicaReceiver=ops.receiver")
                api = named(docs, "Deployment", "munarium-server")
                self.assertIn("name: MUNARIUM_REPLICA_URL", api)
                self.assertIn('secretKeyRef: { name: "reader", key: "readonly" }', api)
                self.assertIn('MUNARIUM_REPLICA_RECEIVER, value: "ops.receiver"', api)
                self.assertIn('MUNARIUM_REPLICA_MAX_CONNS, value: "12"', api)
                for other in (named(docs, "Deployment", "munarium-builder"),
                              named(docs, "StatefulSet", "munarium-search")):
                    for key in ("URL", "RECEIVER", "MAX_CONNS"):
                        self.assertNotIn("MUNARIUM_REPLICA_" + key, other)
                    self.assertNotIn('name: "reader"', other)
                for group in (api, named(docs, "Deployment", "munarium-builder"),
                              named(docs, "StatefulSet", "munarium-search")):
                    self.assertEqual("MUNARIUM_DATABASE_DIRECT_URL" in group, bool(pooler))
                    self.assertIn("MUNARIUM_DATABASE_URL", group)


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class BuilderGroupTests(unittest.TestCase):
    def test_default_and_legacy_values_render_no_builder(self):
        default = render()
        self.assertEqual(default.returncode, 0, default.stderr)
        self.assertNotIn("munarium-builder", default.stdout)
        self.assertNotIn("MUNARIUM_DATASTORE_BUILDER", default.stdout)
        # Explicitly disabled, absent (as under --reuse-values from v1.4) and
        # a disabled group with other keys set all render the same bytes.
        for args in (
            ["--set", "builder.enabled=false"],
            ["--set", "builder=null"],
            ["--set", "builder.enabled=false", "--set", "builder.replicas=4",
             "--set", "builder.staging.sizeLimit=8Gi"],
        ):
            out = render(*args)
            self.assertEqual(out.returncode, 0, out.stderr)
            self.assertEqual(out.stdout, default.stdout, args)

    def test_both_groups_require_an_image_and_name_the_published_one(self):
        templates = ("deployment", "builder", "migrate")
        for template in templates:
            with self.subTest(template), tempfile.TemporaryDirectory() as scratch:
                # Helm reports one template's error, so leave the others out.
                chart = Path(scratch) / "munarium"
                shutil.copytree(CHART, chart)
                for other in set(templates) - {template}:
                    (chart / "templates" / f"{other}.yaml").unlink()
                out = render("--set", "image.repository=", "--set", "builder.enabled=true", chart=chart)
                self.assertNotEqual(out.returncode, 0, "an image repository is required")
                self.assertIn(f"templates/{template}.yaml", out.stderr)
                self.assertIn("image.repository is required", out.stderr)
                self.assertIn("for example docker.io/iokaio/munarium", out.stderr)
                self.assertNotIn("no official public image", out.stderr)

    def test_builder_group_is_outside_every_service_and_route(self):
        docs = documents(*BUILDER)
        builder = named(docs, "Deployment", "munarium-builder")
        self.assertIsNotNone(builder)
        self.assertIn("selector:\n    matchLabels: { app: munarium-builder }", builder)
        self.assertRegex(builder, r"labels:\n        app: munarium-builder\n")
        serving = named(docs, "Deployment", "munarium-server")
        self.assertIn("matchLabels: { app: munarium-server }", serving)
        services = [d for d in docs if "\nkind: Service\n" in "\n" + d]
        self.assertEqual(len(services), 2)
        for svc in services:
            self.assertIn("selector: { app: munarium-server }", svc)
            self.assertNotIn("munarium-builder", svc)
        routes = [d for d in docs if "Route\n" in d]
        self.assertEqual(len(routes), 1)
        for route in routes:
            self.assertNotIn("munarium-builder", route)

    def test_builder_role_settings_and_shared_environment(self):
        docs = documents(*BUILDER, "--set", "sourceStore.account=acct",
                         "--set", "matrix.baseUrl=http://matrix", "--set", "docIntel.provider=azure")
        builder = env_lines(named(docs, "Deployment", "munarium-builder"))
        serving = env_lines(named(docs, "Deployment", "munarium-server"))
        self.assertIn(SERVER_DISK, serving)
        # Builders answer no requests, so they have no delay before they close.
        serving = [line for line in serving if "MUNARIUM_SHUTDOWN_DELAY_SECS" not in line]
        self.assertEqual(builder[: len(serving)], serving, "the builder shares the serving environment")
        self.assertEqual(builder[len(serving):], ROLE_ENV)
        # The serving group never gains the builder role from the chart.
        for line in ROLE_ENV:
            self.assertNotIn(line, serving)

    def test_enabling_the_builder_leaves_the_serving_group_unchanged(self):
        # Only the number of processes that share the database grows.
        for extra in (["--set", "providerReplicaCount=4"],
                      ["--set", "providerReplicaCount=4", "--set", "replicas=3"]):
            before = named(documents(*extra), "Deployment", "munarium-server")
            after = named(documents(*BUILDER, *extra), "Deployment", "munarium-server")
            self.assertEqual(after, before, extra)

    def test_replicas_resources_and_strategy_are_the_groups_own(self):
        docs = documents(*BUILDER, "--set", "replicas=2", "--set", "builder.replicas=3",
                         "--set", "builder.resources.requests.cpu=2",
                         "--set", "builder.resources.limits.memory=4Gi",
                         "--set", "builder.strategy.type=Recreate")
        builder = named(docs, "Deployment", "munarium-builder")
        self.assertIn("\n  replicas: 3\n", builder)
        self.assertRegex(builder, r"resources:\n\s+limits:\n\s+memory: 4Gi\n\s+requests:\n\s+cpu: 2")
        self.assertRegex(builder, r"strategy:\n\s+type: Recreate")
        serving = named(docs, "Deployment", "munarium-server")
        self.assertIn("\n  replicas: 2\n", serving)
        self.assertNotIn("resources:", serving)
        self.assertNotIn("strategy:", serving)

    def test_auto_counts_every_server_process_once(self):
        def counts(*args: str) -> tuple[list[str], list[str] | None]:
            docs = documents(*args)
            builder = named(docs, "Deployment", "munarium-builder")
            return (replica_env(named(docs, "Deployment", "munarium-server")),
                    replica_env(builder) if builder else None)

        prod = ["-f", str(PRODUCTION)]
        self.assertEqual(counts(*prod, *BUILDER), (["7"], ["7"]))
        prod += ["--set", "autoscaling.enabled=false"]
        self.assertEqual(counts(*prod, *BUILDER), (["3"], ["3"]))
        self.assertEqual(counts(*prod, *BUILDER, "--set", "builder.replicas=2"), (["4"], ["4"]))
        self.assertEqual(counts(*prod, *BUILDER, "--set", "builder.replicas=0"), (["2"], ["2"]))
        self.assertEqual(counts(*prod, *BUILDER, "--set", "replicas=0", "--set", "builder.replicas=0"),
                         (["1"], ["1"]))
        # A disabled group runs no process and is not counted.
        self.assertEqual(counts(*prod, "--set", "builder.replicas=5"), (["2"], None))
        # A fixed integer is the same on both groups; omission counts as auto.
        self.assertEqual(counts(*BUILDER, "--set", "providerReplicaCount=7"), (["7"], ["7"]))
        self.assertEqual(counts(*BUILDER), (["3"], ["3"]))

    def test_drain_bound_and_counts_are_validated(self):
        for args, message in (
            (["--set", "builder.shutdownGraceSecs=30"], "builder.shutdownGraceSecs"),
            (["--set", "builder.shutdownGraceSecs=0"], "builder.shutdownGraceSecs"),
            (["--set", "builder.terminationGracePeriodSeconds=10"], "builder.shutdownGraceSecs"),
            (["--set", "builder.replicas=-1"], "builder.replicas"),
            (["--set-string", "builder.replicas=two"], "builder.replicas"),
        ):
            out = render(*BUILDER, *args)
            self.assertNotEqual(out.returncode, 0, args)
            self.assertIn(message, out.stderr, args)
        doc = named(documents(*BUILDER, "--set", "builder.shutdownGraceSecs=50",
                              "--set", "builder.terminationGracePeriodSeconds=60"),
                    "Deployment", "munarium-builder")
        self.assertIn("terminationGracePeriodSeconds: 60", doc)
        self.assertIn('MUNARIUM_SHUTDOWN_GRACE_SECS, value: "50"', doc)

    def test_staging_volumes_render_only_when_sized(self):
        plain = named(documents(*BUILDER), "Deployment", "munarium-builder")
        self.assertEqual(plain.count("emptyDir"), 1)
        self.assertNotIn("/var/munarium/staging", plain)
        self.assertNotIn("MUNARIUM_DATASTORE_STAGING_ROOT", plain)
        sized = named(documents(*BUILDER, "--set", "builder.staging.sizeLimit=64Gi"),
                      "Deployment", "munarium-builder")
        self.assertIn("MUNARIUM_DATASTORE_STAGING_ROOT, value: /var/munarium/staging", sized)
        self.assertIn("- { name: staging, mountPath: /var/munarium/staging }", sized)
        self.assertIn("- { name: scratch, mountPath: /tmp }", sized)
        self.assertIn('- name: staging\n          emptyDir: { sizeLimit: "64Gi" }', sized)
        self.assertEqual(sized.count("emptyDir"), 2)

    def test_workload_identity_reaches_the_builder(self):
        doc = named(documents(*BUILDER, "--set", "workloadIdentity.clientId=cid",
                              "--set", "sourceStore.account=acct"),
                    "Deployment", "munarium-builder")
        self.assertIn("serviceAccountName: munarium", doc)
        self.assertIn('azure.workload.identity/use: "true"', doc)
        self.assertIn('MUNARIUM_AZURE_CLIENT_ID, value: "cid"', doc)


def v14_chart(dest: Path) -> Path | None:
    """Extract the chart at v1.4.0, or None when the tag is unavailable."""
    git = shutil.which("git")
    if not git:
        return None
    out = subprocess.run(
        [git, "-C", str(ROOT), "archive", "--format=tar", "v1.4.0", "server/deploy/helm/munarium"],
        capture_output=True,
        check=False,
    )
    if out.returncode != 0:
        return None
    with tarfile.open(fileobj=BytesIO(out.stdout)) as tar:
        tar.extractall(dest, filter="data")
    return dest / "server/deploy/helm/munarium"


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class ShutdownDelayTests(unittest.TestCase):
    def test_serving_and_search_pods_stay_open_before_they_end(self):
        on = [*SearchServerTests.ON, *BUILDER]
        for extra, delay, serving, search in (([], "10", 40, 55),
                                              (["--set", "shutdownDelaySecs=0"], "0", 30, 45)):
            docs = documents(*on, *extra)
            line = f'MUNARIUM_SHUTDOWN_DELAY_SECS, value: "{delay}"'
            for kind, name, grace in (("Deployment", "munarium-server", serving),
                                      ("StatefulSet", "munarium-search", search)):
                pod = named(docs, kind, name)
                self.assertIn(line, pod, name)
                self.assertIn(f"terminationGracePeriodSeconds: {grace}\n", pod + "\n", name)
            self.assertNotIn("SHUTDOWN_DELAY", named(docs, "Deployment", "munarium-builder"))

    def test_reused_values_keep_the_default_and_other_values_are_refused(self):
        # `helm upgrade --reuse-values` from an earlier release has no key.
        reused = deployment("--set", "shutdownDelaySecs=null")
        self.assertIn('MUNARIUM_SHUTDOWN_DELAY_SECS, value: "10"', reused)
        self.assertIn("terminationGracePeriodSeconds: 40", reused)
        for bad in ("-1", "10s", "1.5"):
            out = render("--set", f"shutdownDelaySecs={bad}")
            self.assertNotEqual(out.returncode, 0, bad)
            self.assertIn("shutdownDelaySecs must be", out.stderr, bad)


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class LegacyUpgradeTests(unittest.TestCase):
    def test_enable_builder_with_reused_v14_defaults(self):
        with tempfile.TemporaryDirectory() as tmp:
            old = v14_chart(Path(tmp))
            if old is None:
                self.skipTest("tag v1.4.0 is not reachable in this checkout")
            chart = Path(tmp) / "candidate"
            shutil.copytree(CHART, chart)
            # Helm --reuse-values carries forward the old chart's defaults.
            shutil.copyfile(old / "values.yaml", chart / "values.yaml")
            args = ("--set", "builder.enabled=true", "--set", "providerReplicaCount=auto")
            rendered = render(*args, chart=chart)
            self.assertEqual(rendered.returncode, 0, rendered.stderr)
            docs = rendered.stdout.split("\n---\n")
            builder = named(docs, "Deployment", "munarium-builder")
            serving = named(docs, "Deployment", "munarium-server")
            self.assertIn("\n  replicas: 1\n", builder)
            self.assertIn("\n      terminationGracePeriodSeconds: 30\n", builder)
            self.assertIn('name: MUNARIUM_SHUTDOWN_GRACE_SECS, value: "20"', builder)
            self.assertEqual(replica_env(builder), ["3"])
            self.assertEqual(replica_env(serving), ["3"])

            stopped = render(*args, "--set", "builder.replicas=0", chart=chart)
            self.assertEqual(stopped.returncode, 0, stopped.stderr)
            stopped_builder = named(stopped.stdout.split("\n---\n"), "Deployment", "munarium-builder")
            self.assertIn("\n  replicas: 0\n", stopped_builder)
            self.assertEqual(replica_env(stopped_builder), ["2"])

            invalid = render(*args, "--set", "builder.shutdownGraceSecs=0", chart=chart)
            self.assertNotEqual(invalid.returncode, 0)

    def test_v14_values_render_exactly_as_the_v14_chart_with_the_tls_opt_out(self):
        with tempfile.TemporaryDirectory() as tmp:
            old = v14_chart(Path(tmp))
            if old is None:
                self.skipTest("tag v1.4.0 is not reachable in this checkout")
            # The v1.4.0 tag predates the published-image default, so pin the tag.
            # 1.6.0 serves TLS by default, on Server and on the gateway; the
            # v1.4 render is reproduced only with both explicit opt-outs. The
            # only differences are Server's opt-out entry with its comment, the
            # dropped capabilities, temporary disk, stated count, gateway routes,
            # startup probe, the Service variables that a pod no longer gets and
            # the migrate job that runs before an upgrade.
            pinned = ["--set", "image.tag=1.4.0"]
            for extra in (
                pinned,
                [*pinned, "--set", "replicas=3", "--set", "sourceStore.account=acct"],
                [*pinned, "--set", "workloadIdentity.clientId=cid", "--set", "sourceStore.account=acct",
                 "--set", "matrix.baseUrl=http://m", "--set", "matrix.adminUrl=http://a",
                 "--set", "docIntel.provider=azure", "--set", "docIntel.endpoint=http://d",
                 "--set", "metrics.scrapeAnnotations=false", "--set", "gateway.enabled=false",
                 "--set", "directGrpc.enabled=false"],
            ):
                before = render(*extra, chart=old)
                after = render(*extra, "--set", "tls.enabled=false", "--set", "gateway.tls.enabled=false")
                self.assertEqual(before.returncode, 0, before.stderr)
                self.assertEqual(after.returncode, 0, after.stderr)
                expected = without_startup_probe(without_migrate_job(after.stdout))
                expected = without_dropped_capabilities(without_tls_opt_out(expected))
                expected = without_replica_count(without_temporary_disk(expected))
                expected = without_shutdown_delay(without_http2_name(expected))
                expected = without_service_link_opt_out(expected)
                self.assertEqual(without_routes(expected), without_routes(before.stdout), extra)
                self.assertNotEqual(render(*extra).stdout, before.stdout, "TLS is the default")


def without_migrate_job(rendered: str) -> str:
    """The render without the job that migrates the database before an upgrade."""
    docs = rendered.split("---\n")
    kept = [d for d in docs if "\nkind: Job\nmetadata:\n  name: munarium-migrate\n" not in d]
    if len(docs) - len(kept) != 1:
        raise AssertionError("expected one migrate job in the render")
    return "---\n".join(kept)


def without_startup_probe(rendered: str) -> str:
    """The render without the probe that holds the other probes back at a start."""
    rendered, found = re.subn(r"          startupProbe:\n(?:            .*\n)+", "", rendered)
    if found != 1:
        raise AssertionError("expected one startupProbe in the render")
    return rendered


def without_tls_opt_out(rendered: str) -> str:
    """The render without the explicit opt-out entry and its comment."""
    opt_out = [
        "            # The explicit plaintext opt-out (tls.enabled: false).\n",
        "            - { name: MUNARIUM_TLS, value: disabled }\n",
    ]
    for line in opt_out:
        if rendered.count(line) != 1:
            raise AssertionError(f"expected one {line!r} in the render")
        rendered = rendered.replace(line, "", 1)
    return rendered


def without_http2_name(rendered: str) -> str:
    """The render without the name that the gateway needs for gRPC without TLS."""
    part = ", appProtocol: kubernetes.io/h2c }"
    if rendered.count(part) != 1:
        raise AssertionError(f"expected one {part!r} in the render")
    return rendered.replace(part, " }", 1)


def without_routes(rendered: str) -> str:
    """The render without the gateway's routes and the limit for silent streams."""
    kinds = re.compile(r"^kind: (HTTPRoute|GRPCRoute|BackendTrafficPolicy)$", re.M)
    return "---\n".join(d for d in rendered.split("---\n") if not kinds.search(d))


def without_replica_count(rendered: str) -> str:
    """The render without the number of Server processes."""
    rendered, found = re.subn(
        r" *# The most Server processes that may share the database\.\n"
        r" *- \{ name: MUNARIUM_REPLICA_COUNT, value: \"\d+\" \}\n", "", rendered)
    if found != 1:
        raise AssertionError("expected one MUNARIUM_REPLICA_COUNT in the render")
    return rendered


def without_shutdown_delay(rendered: str) -> str:
    """The render without the time a serving pod stays open after its stop signal (1.7)."""
    for line in ("      terminationGracePeriodSeconds: 40\n",
                 '            - { name: MUNARIUM_SHUTDOWN_DELAY_SECS, value: "10" }\n'):
        if rendered.count(line) != 1:
            raise AssertionError(f"expected one {line!r} in the render")
        rendered = rendered.replace(line, "", 1)
    return rendered


def without_service_link_opt_out(rendered: str) -> str:
    """The render without the line that keeps Service variables out of a pod."""
    line = "      enableServiceLinks: false\n"
    if rendered.count(line) != 1:
        raise AssertionError(f"expected one {line!r} in the render")
    return rendered.replace(line, "", 1)


def without_dropped_capabilities(rendered: str) -> str:
    """The render without the line that lets Server run in a Restricted namespace."""
    line = "            capabilities: { drop: [ALL] }\n"
    if rendered.count(line) != 1:
        raise AssertionError(f"expected one {line!r} in the render")
    return rendered.replace(line, "", 1)


def without_temporary_disk(rendered: str) -> str:
    """The render without the budget for temporary files and their volume at /tmp."""
    for part in (
        f"            {SERVER_DISK}\n",
        "          volumeMounts:\n            - { name: scratch, mountPath: /tmp }\n",
        "      volumes:\n"
        "        # For uploads, downloads and builds. Disk-backed, lost with the pod.\n"
        "        - name: scratch\n"
        '          emptyDir: { sizeLimit: "18253611008" }\n',
    ):
        if rendered.count(part) != 1:
            raise AssertionError(f"expected one {part!r} in the render")
        rendered = rendered.replace(part, "", 1)
    return rendered


COMPUTE = ["--set", "compute.enabled=true", "--set", "compute.image.repository=example.invalid/compute"]
LARGE = [*COMPUTE, "--set", "compute.large=true",
         "--set", "compute.resources.limits.memory=1600Mi",
         "--set", "compute.terminationGracePeriodSeconds=60"]
COMPUTE_ENV = [
    '- { name: MUNARIUM_COMPUTE_URL, value: "https://munarium-compute:50052" }',
    "- { name: MUNARIUM_COMPUTE_CA_FILE, value: /etc/munarium/compute/ca.crt }",
    "- { name: MUNARIUM_COMPUTE_CERT_FILE, value: /etc/munarium/compute/tls.crt }",
    "- { name: MUNARIUM_COMPUTE_KEY_FILE, value: /etc/munarium/compute/tls.key }",
]


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class SearchServerTests(unittest.TestCase):
    # Only a builder with a build workspace makes the indexes that they hold.
    BUILDS = ["--set", "builder.enabled=true,builder.staging.sizeLimit=8Gi"]
    ON = ["--set", "searchServers.enabled=true,sourceStore.account=acc",
          "--set", "searchServers.artifactStore=indexes,searchServers.disk.size=10Gi", *BUILDS]

    def test_others_hold_the_indexes_only_when_asked(self):
        default = render()
        self.assertNotIn("munarium-search", default.stdout)
        self.assertEqual(render("--set", "searchServers=null").stdout, default.stdout)
        docs = documents(*self.ON, *BUILDER, "--set", "searchServers.replicas=3")
        holder = named(docs, "StatefulSet", "munarium-search")
        for text in ("replicas: 3", "MUNARIUM_SERVER_ROLE, value: search", 'storage: "10Gi"',
                     "topologyKey: kubernetes.io/hostname", 'secretName: "munarium-search-tls"'):
            self.assertIn(text, holder)
        # It gets no credentials of the API.
        self.assertNotIn("MUNARIUM_STATIC_TOKENS", holder)
        self.assertIn("maxUnavailable: 1", named(docs, "PodDisruptionBudget", "munarium-search"))
        origins = ",".join(f"https://munarium-search-{i}.munarium-search:50053" for i in range(3))
        for group in ("munarium-server", "munarium-builder"):
            doc = named(docs, "Deployment", group)
            for text in ("MUNARIUM_SERVER_ROLE, value: serving", f'"{origins}"',
                         "MUNARIUM_RETRIEVAL_MODE, value: datastore",
                         'secretName: "munarium-search-client-tls"', "fsGroup: 65532"):
                self.assertIn(text, doc)
        # The first setting is the kind of store, the second the container. Server
        # does not start with the name of a container in the first.
        for doc in (holder, named(docs, "Deployment", "munarium-server"),
                    named(docs, "Deployment", "munarium-builder")):
            self.assertIn("MUNARIUM_DATASTORE_ARTIFACT_STORE, value: az }", doc)
            self.assertIn('MUNARIUM_DATASTORE_ARTIFACT_CONTAINER, value: "indexes" }', doc)
        # Every process has connections to the database.
        self.assertEqual({n for d in docs for n in replica_env(d)}, {"6"})

    def test_an_s3_store_keeps_the_documents_and_the_indexes(self):
        s3 = ["--set", "sourceStore.s3.bucket=docs,sourceStore.s3.endpoint=http://store:9000",
              "--set", "sourceStore.s3.secretName=store-keys"]
        on = ["--set", "searchServers.enabled=true,searchServers.artifactStore=indexes",
              "--set", "searchServers.disk.size=10Gi", *self.BUILDS, *s3]
        docs = documents(*on)
        for doc in (named(docs, "StatefulSet", "munarium-search"),
                    named(docs, "Deployment", "munarium-server")):
            for text in ("MUNARIUM_SOURCE_STORE, value: s3 }",
                         'MUNARIUM_S3_BUCKET, value: "docs" }',
                         'MUNARIUM_S3_ENDPOINT, value: "http://store:9000" }',
                         'secretKeyRef: { name: "store-keys", key: access-key-id }',
                         "MUNARIUM_S3_SECRET_KEY_REF, value: S3_SECRET_ACCESS_KEY }",
                         'secretKeyRef: { name: "store-keys", key: secret-access-key }',
                         "MUNARIUM_DATASTORE_ARTIFACT_STORE, value: s3 }",
                         'MUNARIUM_DATASTORE_ARTIFACT_CONTAINER, value: "indexes" }'):
                self.assertIn(text, doc)
            self.assertNotIn("AZURE", doc)
        # Without a Secret the pods use the AWS chain, for example the role of the node.
        node = named(documents("--set", "sourceStore.s3.bucket=docs,sourceStore.s3.region=eu-1"),
                     "Deployment", "munarium-server")
        self.assertIn('MUNARIUM_S3_REGION, value: "eu-1" }', node)
        for text in ("secretKeyRef: { name: \"store-keys\"", "MUNARIUM_S3_ACCESS_KEY_ID",
                     "MUNARIUM_DATASTORE_ARTIFACT"):
            self.assertNotIn(text, node)
        for args, said in (
            (["--set", "sourceStore.account=acc"], "not both"),
            (["--set", "sourceStore.s3.endpoint="], "sourceStore.s3.region"),
        ):
            out = render(*on, *args)
            self.assertNotEqual(out.returncode, 0, args)
            self.assertIn(said, out.stderr)

    def groups(self, key, name, *members):
        out = [f"searchServers.{key}.name={name}"]
        out += [f"searchServers.{key}.members[{i}].name={m}" for i, m in enumerate(members)]
        return ["--set-string", ",".join(out)]

    def test_each_group_is_a_set_of_its_own(self):
        new = self.groups("groups", "2", "a", "b")
        docs = documents(*self.ON, *new, "--set", "searchServers.groups.members[1].replicas=3",
                         *self.groups("groupsBefore", "1", "a", "old"))
        self.assertIsNone(named(docs, "StatefulSet", "munarium-search"))
        for group, replicas in (("a", 2), ("b", 3), ("old", 2)):
            name = f"munarium-search-{group}"
            doc = named(docs, "StatefulSet", name)
            labels = f'{{ app: munarium-search-group, munarium.io/search-group: "{group}" }}'
            for text in (f"replicas: {replicas}", "serviceName: munarium-search-group",
                         f'MUNARIUM_SEARCH_GROUP, value: "{group}"',
                         f"    matchLabels: {labels}"):
                self.assertIn(text, doc)
            # One budget for two groups would let both copies of a part stop.
            budget = named(docs, "PodDisruptionBudget", name)
            self.assertIn("maxUnavailable: 1", budget)
            self.assertIn(f"matchLabels: {labels}", budget)

        def origins(group, count):
            return f"{group}=" + ", ".join(
                f"https://munarium-search-{group}-{i}.munarium-search-group:50053"
                for i in range(count))
        for doc in (named(docs, "Deployment", "munarium-server"),
                    named(docs, "StatefulSet", "munarium-search-old")):
            self.assertIn(f'value: "2: {origins("a", 2)}; {origins("b", 3)}"', doc)
            self.assertIn(f'value: "1: {origins("a", 2)}; {origins("old", 2)}"', doc)
            self.assertNotIn("MUNARIUM_SEARCH_SERVERS", doc)
        self.assertIsNotNone(named(docs, "Service", "munarium-search-group"))
        self.assertIsNotNone(named(docs, "NetworkPolicy", "munarium-search-group"))

    def test_groups_replace_servers_with_all_indexes(self):
        docs = documents(*self.ON, *self.groups("groups", "1", "a"),
                         "--set", "searchServers.groupsBefore.all=true")
        # Only the number of processes that share the database is another one.
        whole, before = (re.sub(r'value: "\d+"', "", named(d, "StatefulSet", "munarium-search"))
                         for d in (docs, documents(*self.ON)))
        self.assertEqual(whole, before)
        server = named(docs, "Deployment", "munarium-server")
        for setting in ("MUNARIUM_SEARCH_SERVERS", "MUNARIUM_SEARCH_GROUPS"):
            self.assertIn(setting, server)

    def test_a_wrong_list_of_groups_stops_the_install(self):
        one = self.groups("groups", "1", "a")
        for args, said in (
            (self.groups("groups", "", "a"), "groups.name is required"),
            (self.groups("groups", "1"), "groups.members is required"),
            (self.groups("groups", "1", "A_b"), "lower-case"),
            (self.groups("groups", "1", "a", "a"), "a twice"),
            ([*one, *self.groups("groupsBefore", "1", "a", "b")], "both have the name 1"),
            (self.groups("groupsBefore", "1", "a"), "groupsBefore needs searchServers.groups"),
            ([*one, *self.groups("groupsBefore", "0", "a"),
              "--set", "searchServers.groupsBefore.all=true"], "all and members"),
            ([*one, "--set", "searchServers.groups.members[0].replicas=0"], "positive integer"),
        ):
            out = render(*self.ON, *args)
            self.assertNotEqual(out.returncode, 0, args)
            self.assertIn(said, out.stderr)

    def test_zone_mode_puts_the_copies_of_a_part_in_two_zones(self):
        zones = ["--set", "zones.enabled=true,cell.instances=3,builder.replicas=2"]
        rule = ["- maxSkew: 1", "minDomains: 2", "topologyKey: topology.kubernetes.io/zone",
                "whenUnsatisfiable: DoNotSchedule", "nodeTaintsPolicy: Honor",
                "matchLabelKeys: [controller-revision-hash]"]
        group = self.groups("groups", "1", "a")
        for args, name, labels in (
            ([], "munarium-search", "{ app: munarium-search }"),
            (group, "munarium-search-a",
             '{ app: munarium-search-group, munarium.io/search-group: "a" }'),
        ):
            doc = named(documents(*self.ON, *zones, *args), "StatefulSet", name)
            lines = [*rule, f"labelSelector: {{ matchLabels: {labels} }}"]
            self.assertIn("\n".join(" " * (8 if i == 0 else 10) + line
                                    for i, line in enumerate(lines)), doc)
            self.assertEqual(doc.count("topologyKey: topology.kubernetes.io/zone"), 1)
            self.assertIn("topologyKey: kubernetes.io/hostname", doc)
        own = "searchServers.topologySpreadConstraints[0].maxSkew=1"
        for args, said in (
            (["--set", "searchServers.replicas=1"], "searchServers.replicas of at least 2"),
            ([*group, "--set", "searchServers.groups.members[0].replicas=1"],
             "replicas of the search group a of at least 2"),
            (["--set", own], "zones.enabled conflicts with searchServers.topologySpreadConstraints"),
        ):
            out = render(*self.ON, *zones, *args)
            self.assertNotEqual(out.returncode, 0, args)
            self.assertIn(said, out.stderr)

    def test_somebody_must_be_able_to_build(self):
        for args in (["--set", "builder.enabled=false"], ["--set", "builder=null"],
                     ["--set", "builder.staging.sizeLimit="], ["--set", "builder.staging=null"]):
            out = render(*self.ON, *args)
            self.assertNotEqual(out.returncode, 0, args)
            self.assertIn("needs builder.enabled=true and builder.staging.sizeLimit", out.stderr)
        # The builders may be stopped for a while.
        documents(*self.ON, "--set", "builder.replicas=0")

    def test_an_incomplete_setting_stops_the_install(self):
        for option in ("sourceStore.account", "searchServers.artifactStore",
                       "searchServers.disk.size"):
            out = render(*self.ON, "--set", option + "=")
            self.assertNotEqual(out.returncode, 0)
            self.assertIn(option, out.stderr)


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class ComputeWorkerTests(unittest.TestCase):
    def test_default_disabled_and_absent_values_render_nothing_for_it(self):
        default = render()
        self.assertEqual(default.returncode, 0, default.stderr)
        self.assertNotIn("compute", default.stdout.lower())
        for args in (
            ["--set", "compute=null"],
            ["--set", "compute.enabled=false", "--set", "compute.replicas=4",
             "--set", "compute.resources.limits.memory=1Mi"],
        ):
            out = render(*args)
            self.assertEqual(out.returncode, 0, out.stderr)
            self.assertEqual(out.stdout, default.stdout, args)

    def test_values_reused_from_a_release_without_the_key_get_the_defaults(self):
        with tempfile.TemporaryDirectory() as tmp:
            chart = Path(tmp) / "chart"
            shutil.copytree(CHART, chart)
            values = (chart / "values.yaml").read_text(encoding="utf-8")
            start = values.index("\ncompute:\n")
            end = values.index("\n# HTTPS on Server's REST listener", start)
            (chart / "values.yaml").write_text(values[:start] + values[end:], encoding="utf-8")
            reused = render(*COMPUTE, chart=chart)
            self.assertEqual(reused.returncode, 0, reused.stderr)
            self.assertEqual(reused.stdout, render(*COMPUTE).stdout)

    def test_worker_autoscaler_owns_replicas_only_with_a_bounded_queue_pool(self):
        options = [*COMPUTE, "--set", "compute.queue.name=red"]
        manual = documents(*options)
        self.assertIsNone(named(manual, "HorizontalPodAutoscaler", "munarium-compute"))
        self.assertIn("  replicas: 1", named(manual, "Deployment", "munarium-compute"))
        auto = [*options, "--set", "compute.autoscaling.enabled=true,compute.autoscaling.maxReplicas=8"]
        docs = documents(*auto)
        self.assertNotIn("  replicas:", named(docs, "Deployment", "munarium-compute"))
        self.assertIn('munarium.io/compute-queue: "red"', named(docs, "Deployment", "munarium-server"))
        hpa = named(docs, "HorizontalPodAutoscaler", "munarium-compute")
        for field in ("apiVersion: autoscaling/v2", "minReplicas: 1", "maxReplicas: 8",
                      "name: munarium_compute_desired_workers", "deployment: munarium-server",
                      'queue: "red"', "type: AverageValue", 'averageValue: "1"',
                      "stabilizationWindowSeconds: 300", "periodSeconds: 60", "value: 1"):
            self.assertIn(field, hpa)
        for option, reason in (("queue.enabled=false", "Remove compute.queue.enabled"),
                               ("autoscaling.minReplicas=0", "positive minReplicas"),
                               ("autoscaling.minReplicas=9", "exceeds maxReplicas"),
                               ("queue.name=red/blue", "Kubernetes label")):
            out = render(*auto, "--set", "compute." + option)
            self.assertNotEqual(out.returncode, 0)
            self.assertIn(reason, out.stderr)

    def test_queue_policy_revision(self):
        name = "MUNARIUM_COMPUTE_POLICY_REVISION"
        self.assertIn(f'{name}, value: "1"', deployment(*COMPUTE))
        option = "compute.queue.policyRevision"
        maximum = "9223372036854775807"
        doc = deployment(*COMPUTE, "--set-string", f"{option}={maximum}")
        self.assertIn(f'{name}, value: "{maximum}"', doc)
        for invalid in ("0", "9223372036854775808"):
            out = render(*COMPUTE, "--set-string", f"{option}={invalid}")
            self.assertNotEqual(out.returncode, 0)
            self.assertIn(option, out.stderr)

    def test_queue_peers_discovery_and_drain(self):
        options = COMPUTE
        docs = documents(*options, *BUILDER, "--set", "compute.queue.environment=lab,compute.queue.name=red",
                         "--set", "compute.queue.connections=24,compute.queue.waitMs=30001",
                         "--set", "compute.queue.parallelism=1,compute.queue.callDeadlineSecs=200")
        server = named(docs, "Deployment", "munarium-server")
        worker = named(docs, "Deployment", "munarium-compute")
        for setting, value in (("ENVIRONMENT", "lab"), ("QUEUE", "red"), ("CONNECTIONS", "24")):
            key = "DEPLOYMENT_ENVIRONMENT_ID" if setting == "ENVIRONMENT" else "COMPUTE_" + setting
            self.assertIn(f'MUNARIUM_{key}, value: "{value}"', server)
            self.assertIn(f'COMPUTE_{setting}, value: "{value}"', worker)
        builder = named(docs, "Deployment", "munarium-builder")
        self.assertIn('MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID, value: "lab"', builder)
        self.assertNotIn("MUNARIUM_COMPUTE_", builder)
        self.assertIn('COMPUTE_PARALLELISM, value: "1"', worker)
        self.assertIn('MUNARIUM_SHUTDOWN_GRACE_SECS, value: "86"', server)
        self.assertIn("terminationGracePeriodSeconds: 111", server)
        self.assertIn("terminationGracePeriodSeconds: 60", worker)
        self.assertIn("clusterIP: None", named(docs, "Service", "munarium-compute"))
        route = named(docs, "HTTPRoute", "munarium-rest")
        self.assertIn("type: PathPrefix, value: /mcp", route)
        self.assertIn("request: 210s", route)
        self.assertIn("backendRequest: 210s", route)
        self.assertEqual(route.count("backendRefs:"), 3)

    def test_queue_sizes_both_ends_for_rotation_at_maximum_scale(self):
        options = [*COMPUTE, "--set", "autoscaling.enabled=true",
                   "--set", "autoscaling.maxReplicas=50,resources.requests.cpu=1"]
        docs = documents(*options)
        for name, prefix in (("munarium-server", "MUNARIUM_"), ("munarium-compute", "")):
            self.assertIn(f'{prefix}COMPUTE_CONNECTIONS, value: "102"', named(docs, "Deployment", name))
        # The derived connections also count against the worker memory limit.
        out = render(*options, "--set", "strategy.rollingUpdate.maxSurge=25%,compute.resources.limits.memory=768Mi")
        self.assertNotEqual(out.returncode, 0)
        self.assertIn("more worker memory", out.stderr)

    def test_queue_refuses_invalid_identity_and_insufficient_room(self):
        for option, reason in (
            ("queue.name= ", "trimmed name"),
            ("enabled=true,downloadDiskBytes=67108863", "PostgreSQL originals"),
            ("queue.connections=500", "more worker memory"),
            ("queue.length=2,compute.queue.tenant=3", "tokenRuns <= tenant"),
            ("terminationGracePeriodSeconds=59", "at least 60"),
            ("large=true,compute.resources.limits.memory=1536Mi", "more worker memory"),
        ):
            out = render(*COMPUTE, "--set", "compute." + option)
            self.assertNotEqual(out.returncode, 0, option)
            self.assertIn(reason, out.stderr)

    def test_the_worker_gets_its_certificate_and_nothing_else(self):
        doc = named(documents(*COMPUTE), "Deployment", "munarium-compute")
        self.assertEqual(env_lines(doc), [
            "- { name: COMPUTE_CA_FILE, value: /etc/munarium/compute/ca.crt }",
            "- { name: COMPUTE_CERT_FILE, value: /etc/munarium/compute/tls.crt }",
            "- { name: COMPUTE_KEY_FILE, value: /etc/munarium/compute/tls.key }",
            '- { name: COMPUTE_SERVER_NAME, value: "munarium-server" }',
            '- { name: COMPUTE_ENVIRONMENT, value: "local" }',
            '- { name: COMPUTE_QUEUE, value: "default" }',
            '- { name: COMPUTE_CONNECTIONS, value: "16" }',
            '- { name: COMPUTE_STANDARD_MILLICORES, value: "500" }',
            '- { name: COMPUTE_LARGE_MILLICORES, value: "1000" }',
            '- { name: COMPUTE_EXCLUDE_TICKETS, value: "8" }',
            '- { name: COMPUTE_EXCLUDE_MS, value: "3000" }',
        ])
        for line in (
            "automountServiceAccountToken: false",
            "enableServiceLinks: false",
            "runAsNonRoot: true",
            "runAsUser: 65532",
            "seccompProfile: { type: RuntimeDefault }",
            "readOnlyRootFilesystem: true",
            "allowPrivilegeEscalation: false",
            "capabilities: { drop: [ALL] }",
            "terminationGracePeriodSeconds: 60",
            "kubernetes.io/arch: amd64",
            "exec: { command: [/worker, live] }",
            "exec: { command: [/worker, ready] }",
        ):
            self.assertIn(line, doc)
        self.assertRegex(doc, r'limits:\n\s+cpu: "2"\n\s+memory: 1Gi\n\s+requests:\n\s+cpu: "1"\n\s+memory: 1Gi')
        self.assertEqual(doc.count("secretName:"), 1)
        self.assertIn('secretName: "munarium-compute-tls"', doc)
        self.assertEqual(doc.count("mountPath:"), 1)
        for absent in ("emptyDir", "serviceAccountName", "hostPath", "envFrom", "privileged"):
            self.assertNotIn(absent, doc)

    def test_only_serving_pods_reach_the_worker_and_it_reaches_nothing(self):
        docs = documents(*COMPUTE, *BUILDER)
        policy = named(docs, "NetworkPolicy", "munarium-compute")
        spec = policy.split("\nspec:\n", 1)[1]
        self.assertEqual(spec.rstrip(), """  podSelector:
    matchLabels: { app: munarium-compute }
  policyTypes: [Ingress, Egress]
  ingress:
    - from:
        - podSelector:
            matchLabels: { app: munarium-server }
      ports:
        - { protocol: TCP, port: 50052 }
  egress: []""")
        service = named(docs, "Service", "munarium-compute")
        self.assertIn("selector: { app: munarium-compute }", service)
        self.assertNotIn("type:", service)
        for route in (d for d in docs if "Route\n" in d):
            self.assertNotIn("compute", route)

    def test_serving_pods_get_all_four_settings_and_builders_none(self):
        plain = documents(*BUILDER)
        for extra in ([], ["--set", "tls.enabled=false"]):
            docs = documents(*COMPUTE, *BUILDER, *extra)
            serving = named(docs, "Deployment", "munarium-server")
            self.assertEqual(env_lines(serving)[-4:], COMPUTE_ENV)
            self.assertIn("- { name: compute-client, mountPath: /etc/munarium/compute, readOnly: true }", serving)
            self.assertIn('secretName: "munarium-compute-client-tls"', serving)
            self.assertIn("fsGroup: 65532", serving)
            self.assertNotIn("compute", named(docs, "Deployment", "munarium-builder"))
        builder = named(documents(*COMPUTE, *BUILDER), "Deployment", "munarium-builder")
        identity = '            - { name: MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID, value: "local" }\n'
        self.assertEqual(builder.count(identity), 1)
        self.assertEqual(builder.replace(identity, ""), named(plain, "Deployment", "munarium-builder"))

    def test_names_and_image_are_configurable(self):
        app = re.search(r'^appVersion: "([^"]+)"', (CHART / "Chart.yaml").read_text(encoding="utf-8"), re.M)[1]
        default = named(documents(*COMPUTE), "Deployment", "munarium-compute")
        self.assertIn(f'image: "example.invalid/compute:{app}"', default)
        docs = documents(*COMPUTE, "--set", "compute.tls.secretName=worker-pair",
                         "--set", "compute.tls.clientSecretName=server-pair",
                         "--set", "compute.tls.serverName=caller.example",
                         "--set", "compute.image.digest=sha256:abc", "--set", "compute.replicas=3")
        worker = named(docs, "Deployment", "munarium-compute")
        self.assertIn('image: "example.invalid/compute@sha256:abc"', worker)
        self.assertIn('secretName: "worker-pair"', worker)
        self.assertIn('COMPUTE_SERVER_NAME, value: "caller.example"', worker)
        self.assertIn("\n  replicas: 3\n", worker)
        self.assertIn('secretName: "server-pair"', named(docs, "Deployment", "munarium-server"))

    def test_the_smallest_amounts_render_and_less_is_refused(self):
        smallest = ["--set-string", "compute.resources.requests.cpu=1000m",
                    "--set", "compute.resources.limits.cpu=1",
                    "--set", "compute.resources.limits.memory=768Mi",
                    "--set", "compute.resources.requests.memory=768Mi",
                    "--set", "compute.terminationGracePeriodSeconds=60"]
        self.assertIn("memory: 768Mi", named(documents(*COMPUTE, *smallest), "Deployment", "munarium-compute"))
        for args, message in (
            (["--set", "compute.resources.limits.cpu=null"], "finite CPU and memory limits"),
            (["--set-string", "compute.resources.requests.cpu=999m"], "requests.cpu (999m) must be at least 1"),
            (["--set", "compute.resources.requests.cpu=0.5"], "requests.cpu (0.5) must be at least 1"),
            (["--set", "compute.resources.requests.cpu=null", "--set", "compute.resources.limits.cpu=null"],
             "requests.cpu (none) must be at least 1"),
            (["--set-string", "compute.resources.limits.cpu=500m"], "limits.cpu (500m) must be at least 1"),
            (["--set", "compute.resources.limits.memory=767Mi"], "limits.memory (767Mi) must be at least 768Mi"),
            (["--set", "compute.resources.limits.memory=null"], "limits.memory (none) must be at least 768Mi"),
            (["--set", "compute.resources.limits.memory=1G"], "write it in Mi or Gi"),
            (["--set", "compute.terminationGracePeriodSeconds=15"], "must be at least 60"),
            (["--set", "compute.replicas=-1"], "compute.replicas"),
            (["--set", "compute.image.repository="], "compute.image.repository is required"),
        ):
            out = render(*COMPUTE, *args)
            self.assertNotEqual(out.returncode, 0, args)
            self.assertIn(message, out.stderr, args)

    def test_large_tables_set_both_sides_and_need_more_memory_and_time(self):
        docs = documents(*LARGE, *BUILDER)
        worker = named(docs, "Deployment", "munarium-compute")
        self.assertEqual(env_lines(worker)[-1], "- { name: COMPUTE_LARGE, value: enabled }")
        self.assertIn("memory: 1600Mi", worker)
        self.assertIn("terminationGracePeriodSeconds: 60", worker)
        serving = named(docs, "Deployment", "munarium-server")
        self.assertEqual(env_lines(serving)[-5:],
                         [*COMPUTE_ENV, "- { name: MUNARIUM_COMPUTE_LARGE, value: enabled }"])
        self.assertNotIn("LARGE", named(docs, "Deployment", "munarium-builder"))
        standard = render(*COMPUTE)
        self.assertEqual(standard.returncode, 0, standard.stderr)
        self.assertNotIn("name: COMPUTE_LARGE,", standard.stdout)
        self.assertNotIn("name: MUNARIUM_COMPUTE_LARGE,", standard.stdout)
        for off in ("false", "null"):
            self.assertEqual(render(*COMPUTE, "--set", f"compute.large={off}").stdout, standard.stdout)
        for args, message in (
            (["--set", "compute.resources.limits.memory=1535Mi"],
             "more worker memory"),
            (["--set", "compute.resources.limits.memory=null"], "limits.memory (none) must be at least 768Mi"),
            (["--set", "compute.terminationGracePeriodSeconds=45"], "must be at least 60"),
            (["--set-string", "compute.large=yes"], 'compute.large must be true or false; got "yes"'),
        ):
            out = render(*LARGE, *args)
            self.assertNotEqual(out.returncode, 0, args)
            self.assertIn(message, out.stderr, args)


POD_RESTRICTED = [
    "        runAsNonRoot: true",
    "        seccompProfile: { type: RuntimeDefault }",
]
CONTAINER_RESTRICTED = [
    "            allowPrivilegeEscalation: false",
    "            capabilities: { drop: [ALL] }",
]
# Settings that the standard forbids or limits to some values. The chart needs
# none of them, so this is stricter: every use is a gap, in block or flow style.
NEVER = re.compile(
    r"(?:^|[ {,])(?:host(?:Network|PID|IPC|Port|Path|Users|Process)|privileged|procMount"
    r"|add|runAsNonRoot: false|runAsUser: 0|sysctls|seLinuxOptions|appArmorProfile)(?::|$|[ ,}])"
)
APPARMOR = re.compile(
    r" *container\.apparmor\.security\.beta\.kubernetes\.io/[^:]+:(?! *(?:runtime/default|localhost/\S+)$)"
)
VOLUMES = {"configMap", "csi", "downwardAPI", "emptyDir", "ephemeral",
           "persistentVolumeClaim", "projected", "secret"}


def block(lines: list[str], start: int) -> list[str]:
    """The lines below `lines[start]` that are indented deeper, or are list items."""
    indent = len(lines[start]) - len(lines[start].lstrip())
    for end in range(start + 1, len(lines)):
        line = lines[end]
        depth = len(line) - len(line.lstrip())
        if line.strip() and (depth < indent or (depth == indent and not line.lstrip().startswith("- "))):
            return lines[start + 1 : end]
    return lines[start + 1 :]


def restricted_gaps(doc: str) -> list[str]:
    """What keeps this workload's pods out of a namespace that enforces Restricted."""
    lines = [line for line in doc.splitlines() if not line.lstrip().startswith("#")]
    gaps = [f"forbidden: {line.strip()}" for line in lines if NEVER.search(line) or APPARMOR.match(line)]
    # A container may leave the profile out, but not choose a weaker one.
    allowed = POD_RESTRICTED[1].strip()
    gaps.extend(f"profile: {line.strip()}" for line in lines
                if "seccompProfile" in line and line.strip() != allowed)
    # The lists below are read in block style only.
    gaps.extend(f"not readable: {line.strip()}" for line in lines
                if re.match(r" +(?:initContainers|containers|ephemeralContainers|volumes): *\S", line))

    def missing(where: str, indent: int, text: list[str], wanted: list[str]) -> None:
        key = " " * indent + "securityContext:"
        found = block(text, text.index(key)) if key in text else []
        gaps.extend(f"{where}: {line.strip()}" for line in wanted if line not in found)

    missing("pod", 6, lines, POD_RESTRICTED)
    groups = [n for n, line in enumerate(lines)
              if re.fullmatch(r"      (initContainers|containers|ephemeralContainers):", line)]
    containers = 0
    for group in groups:
        text = block(lines, group)
        starts = [n for n, line in enumerate(text) if line.startswith("        - ")]
        for start, end in zip(starts, [*starts[1:], len(text)]):
            containers += 1
            missing(text[start].strip(), 10, text[start:end], CONTAINER_RESTRICTED)
    if not containers:
        gaps.append("no container found")
    for n, line in enumerate(lines):
        if re.fullmatch(r"      volumes:", line):
            text = block(lines, n)
            starts = [n for n, line in enumerate(text) if line.startswith("        - ")]
            for start, end in zip(starts, [*starts[1:], len(text)]):
                keys = re.findall(r"^        (?:- (?:\{ name: [\w-]+, )?|  )(\w+):",
                                  "\n".join(text[start:end]), re.MULTILINE)
                kinds = set(keys) - {"name"}
                if not kinds or kinds - VOLUMES:
                    gaps.append(f"volume: {text[start].strip()}")
    return gaps


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class RestrictedPodTests(unittest.TestCase):
    """Every pod that the chart creates itself. CloudNativePG and the gateway's
    controller create the pods for `Cluster` and `Gateway`."""

    def workloads(self, compute: list[str] = COMPUTE) -> list[str]:
        docs = documents(*BUILDER, *compute, *SearchServerTests.ON, "--set", "metrics.scrapeAnnotations=true")
        return [d for d in docs if "\n      containers:\n" in d]

    def test_every_pod_has_the_settings_that_restricted_asks_for(self):
        found = self.workloads()
        names = sorted(re.search(r"^  name: (.+)$", d, re.MULTILINE)[1] for d in found)
        self.assertEqual(names, ["munarium-builder", "munarium-compute", "munarium-migrate",
                                 "munarium-search", "munarium-server"])
        # A template with a pod that these values leave out would escape the check.
        templates = (CHART / "templates").glob("*.yaml")
        with_pods = [t.name for t in templates if "containers:" in t.read_text(encoding="utf-8")]
        self.assertEqual(sorted(with_pods), ["builder.yaml", "compute.yaml", "deployment.yaml",
                                             "migrate.yaml", "search.yaml"])
        for name, doc in zip(names, sorted(found, key=lambda d: re.search(r"^  name: (.+)$", d, re.MULTILINE)[1])):
            with self.subTest(workload=name):
                self.assertEqual(restricted_gaps(doc), [])
                # Kubernetes would add a variable for each Service of the namespace.
                self.assertIn("\n      enableServiceLinks: false\n", doc)
        large = self.workloads(LARGE)
        self.assertEqual(len(large), len(found))
        self.assertEqual(sum("_LARGE, value: enabled" in doc for doc in large), 2)
        for doc in large:
            self.assertEqual(restricted_gaps(doc), [])

    def test_each_missing_or_forbidden_setting_is_found(self):
        for doc in self.workloads():
            for line in POD_RESTRICTED + CONTAINER_RESTRICTED:
                with self.subTest(removed=line.strip()):
                    self.assertIn(line + "\n", doc)
                    self.assertEqual(len(restricted_gaps(doc.replace(line + "\n", "", 1))), 1)
            head = "      containers:\n"
            inner = "            allowPrivilegeEscalation: false\n"
            for weaker in (
                "            seccompProfile: { type: Unconfined }\n",
                "            seccompProfile:\n              type: Unconfined\n",
                "            privileged: true\n",
                "            runAsUser: 0\n",
                "            runAsNonRoot: false\n",
                "            procMount: Unmasked\n",
                "            appArmorProfile: { type: Unconfined }\n",
            ):
                with self.subTest(container=weaker.strip()):
                    self.assertEqual(len(restricted_gaps(doc.replace(inner, inner + weaker, 1))), 1)
            notes = "  template:\n    metadata:\n"
            key = "container.apparmor.security.beta.kubernetes.io/munarium-server"
            for value, count in (("unconfined", 1), ("runtime/default", 0), ("localhost/munarium", 0)):
                with self.subTest(apparmor=value):
                    noted = doc.replace(notes, f"{notes}      annotations:\n        {key}: {value}\n", 1)
                    self.assertNotEqual(noted, doc)
                    self.assertEqual(len(restricted_gaps(noted)), count)
            for volume in (
                "        - {name: data, nfs: {server: x}}\n",
                "        - { name: data, nfs: { server: x } }\n",
                "        - name: data\n          nfs: { server: x }\n",
                "        - name: data\n          nfs:\n            server: x\n",
                "        - name: data\n",
            ):
                with self.subTest(volume=volume):
                    self.assertEqual(len(restricted_gaps(f"{doc}\n      volumes:\n{volume}")), 1)
            for broken in (
                doc + "\n      volumes: [{ name: data, nfs: { server: x } }]\n",
                doc.replace(head, "      securityContext: { hostPID: true }\n" + head, 1),
                doc.replace(head, "      hostNetwork: true\n" + head, 1),
                doc.replace(head, "      initContainers:\n        - name: extra\n          image: x\n" + head, 1),
                doc.replace("{ drop: [ALL] }", "{ drop: [NET_RAW] }", 1),
                doc + "\n      volumes:\n        - name: host\n          hostPath: { path: / }\n",
                doc.replace(head, "      other:\n", 1),
            ):
                self.assertNotEqual(broken, doc)
                self.assertNotEqual(restricted_gaps(broken), [])


def quantity(text: str) -> int:
    """A Kubernetes amount of bytes, as far as these tests write one."""
    number, unit = re.fullmatch(r"(\d+)(|Mi|Gi)", text).groups()
    return int(number) * {"": 1, "Mi": 1 << 20, "Gi": 1 << 30}[unit]


def temporary_disk_gaps(doc: str) -> list[str]:
    """Why Server could not pass an upload or a download through /tmp in this pod."""
    lines = [line for line in doc.splitlines() if not line.lstrip().startswith("#")]
    gaps = []
    budgets = re.findall(r'^            - \{ name: MUNARIUM_DOWNLOAD_DISK_BYTES, value: "(\d+)" \}$',
                         "\n".join(lines), re.MULTILINE)
    if len(budgets) != 1:
        gaps.append(f"{len(budgets)} budgets")
    mounts = [line for line in lines if re.search(r"mountPath: [\"']?/tmp[\"']?(?:[ ,}]|$)", line)]
    if mounts != ["            - { name: scratch, mountPath: /tmp }"]:
        gaps.append(f"/tmp: {mounts}")
    text = block(lines, lines.index("      volumes:")) if "      volumes:" in lines else []
    limits = re.findall(r'^        - name: scratch\n          emptyDir: \{ sizeLimit: "(\w+)" \}$',
                        "\n".join(text), re.MULTILINE)
    if len(limits) != 1:
        gaps.append(f"{len(limits)} disk-backed volumes")
    elif budgets and quantity(limits[0]) <= int(budgets[0]):
        gaps.append(f"limit {limits[0]} does not exceed the budget {budgets[0]}")
    return gaps


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class TemporaryDiskTests(unittest.TestCase):
    """Server writes raw uploads and original downloads to /tmp. Its root file
    system is read-only, so without this volume both fail with HTTP 500."""

    # Without the certificate, a serving pod has no other volume.
    BARE = ["--set", "tls.enabled=false", "--set", "gateway.enabled=false"]

    def servers(self, *args: str) -> dict[str, str]:
        """Every pod that serves: all but the compute worker and the migrate job, which write no file."""
        docs = [d for d in documents(*COMPUTE, *args) if "\n      containers:\n" in d]
        pods = {re.search(r"^  name: (.+)$", d, re.MULTILINE)[1]: d for d in docs}
        self.assertNotIn("emptyDir", pods.pop("munarium-compute"))
        job = pods.pop("munarium-migrate")
        # It runs Server's image for `migrate` alone, which only talks to PostgreSQL.
        self.assertIn("\n          args:\n            - migrate\n", job)
        self.assertNotIn("emptyDir", job)
        return pods

    def test_every_server_pod_can_write_to_tmp_within_its_limit(self):
        for args in ([], self.BARE, ["--set", "downloadDiskBytes=67108864"],
                     ["--set", "downloadDiskBytes=549755813888"],
                     ["--set", "builder.staging.sizeLimit=8Gi"],
                     [*self.BARE, "--set", "builder.staging.sizeLimit=64Mi"]):
            pods = self.servers(*BUILDER, *args)
            self.assertEqual(sorted(pods), ["munarium-builder", "munarium-server"])
            for name, doc in pods.items():
                with self.subTest(args=args, workload=name):
                    self.assertEqual(temporary_disk_gaps(doc), [])
        alone = deployment(*self.BARE)
        self.assertEqual(alone.count("mountPath"), 1)
        self.assertEqual(temporary_disk_gaps(alone), [])
        smallest = deployment("--set", "downloadDiskBytes=1")
        self.assertEqual(temporary_disk_gaps(smallest), [])

    def test_a_missing_or_unsuitable_part_is_found(self):
        for doc in self.servers(*BUILDER).values():
            limit = re.search(r"          emptyDir: \{ sizeLimit: .*\}\n", doc)[0]
            volume = "        - name: scratch\n" + limit
            mount = "            - { name: scratch, mountPath: /tmp }\n"
            budget = re.search(r"            - \{ name: MUNARIUM_DOWNLOAD_DISK_BYTES.*\n", doc)[0]
            for part, instead in (
                (volume, ""),
                (volume, "        - name: scratch\n          emptyDir: { medium: Memory }\n"),
                (volume, "        - name: scratch\n          emptyDir: {}\n"),
                (volume, "        - name: scratch\n          configMap: { name: x }\n"),
                (mount, ""),
                (mount, mount.replace(" }", ", readOnly: true }")),
                (mount, mount.replace("/tmp", "/var/tmp")),
                (mount, mount + "            - { name: other, mountPath: /tmp }\n"),
                (budget, ""),
                (budget, budget + budget),
                (limit, '          emptyDir: { sizeLimit: "1" }\n'),
            ):
                with self.subTest(part=part.strip(), instead=instead.strip()):
                    self.assertEqual(doc.count(part), 1)
                    self.assertEqual(len(temporary_disk_gaps(doc.replace(part, instead, 1))), 1)

    def test_one_value_sets_the_budget_and_the_limit(self):
        with tempfile.TemporaryDirectory() as tmp:
            values = Path(tmp) / "values.yaml"
            # A whole number in a values file reaches the template as a float.
            values.write_text("downloadDiskBytes: 34359738368\n", encoding="utf-8")
            for args in (["-f", str(values)], ["--set", "downloadDiskBytes=34359738368"],
                         ["--set-string", "downloadDiskBytes=34359738368"]):
                with self.subTest(args=args):
                    doc = self.servers(*args)["munarium-server"]
                    self.assertIn('MUNARIUM_DOWNLOAD_DISK_BYTES, value: "34359738368"', doc)
                    self.assertIn('emptyDir: { sizeLimit: "35433480192" }', doc)

    def test_reused_values_without_the_key_get_the_default(self):
        self.assertEqual(deployment("--set", "downloadDiskBytes=null"), deployment())
        self.assertIn(SERVER_DISK, deployment())

    def test_other_budgets_fail_the_render(self):
        for value in ("0", "-1", "1.5", "16Gi", "1e10", "", "1000000000000000"):
            with self.subTest(value=value):
                out = render("--set", f"downloadDiskBytes={value}")
                self.assertNotEqual(out.returncode, 0)
                self.assertIn("downloadDiskBytes must be a positive whole number of bytes", out.stderr)

    def test_the_builder_has_the_same_disk_and_the_space_for_its_builds(self):
        pods = self.servers(*BUILDER)
        plain, serving = (pods[name] for name in ("munarium-builder", "munarium-server"))
        for part in (SERVER_DISK, "- { name: scratch, mountPath: /tmp }",
                     'name: scratch\n          emptyDir: { sizeLimit: "18253611008" }'):
            self.assertIn(part, serving)
            self.assertIn(part, plain)
        for size, extra in (("8Gi", 8 << 30), ("1.5Ti", 3 << 39), ("500M", 500 * 10**6), ("10e9", 10**10),
                            ("8589934592", 8 << 30), ("64Mi", 64 << 20)):
            with self.subTest(size=size):
                doc = self.servers(*BUILDER, "--set", f"builder.staging.sizeLimit={size}")["munarium-builder"]
                self.assertIn(f'name: staging\n          emptyDir: {{ sizeLimit: "{size}" }}', doc)
                self.assertIn(f'name: scratch\n          emptyDir: {{ sizeLimit: "{(17 << 30) + extra}" }}', doc)
        out = render(*BUILDER, "--set", "builder.staging.sizeLimit=much")
        self.assertNotEqual(out.returncode, 0)
        self.assertIn('builder.staging.sizeLimit: cannot read the amount "much"', out.stderr)


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class ListenerTlsTests(unittest.TestCase):
    def assert_tls(self, doc: str) -> None:
        env = env_lines(doc)
        self.assertIn("- { name: MUNARIUM_TLS_CERT_FILE, value: /etc/munarium/tls/tls.crt }", env)
        self.assertIn("- { name: MUNARIUM_TLS_KEY_FILE, value: /etc/munarium/tls/tls.key }", env)
        self.assertFalse([line for line in env if line.startswith("- { name: MUNARIUM_TLS,")])
        self.assertIn("httpGet: { path: /healthz, port: 8080, scheme: HTTPS }", doc)
        self.assertIn("httpGet: { path: /readyz, port: 8080, scheme: HTTPS }", doc)
        self.assertIn("- { name: tls, mountPath: /etc/munarium/tls, readOnly: true }", doc)
        self.assertIn('secretName: "munarium-server-tls"', doc)
        self.assertIn("defaultMode: 0440", doc)
        self.assertIn("fsGroup: 65532", doc)

    def test_tls_is_the_default_for_every_server_group(self):
        docs = documents("--set", "builder.enabled=true")
        self.assert_tls(named(docs, "Deployment", "munarium-server"))
        self.assert_tls(named(docs, "Deployment", "munarium-builder"))
        policy = named(docs, "BackendTLSPolicy", "munarium-server-backend-tls")
        self.assertIsNotNone(policy, "the gateway verifies Server's certificate")
        self.assertIn('name: "munarium-server-ca"', policy)
        self.assertIn('hostname: "munarium-server"', policy)
        self.assertIn("kind: Service, name: munarium-server", policy)

    def test_values_without_a_tls_key_render_tls(self):
        # `--reuse-values` from a 1.5 release carries no `tls` key.
        self.assert_tls(deployment("--set", "tls=null"))

    def test_the_gateway_policy_requires_a_ca_and_a_name(self):
        for key in ("tls.backend.caConfigMap", "tls.backend.hostname"):
            out = render("--set-string", f"{key}=")
            self.assertNotEqual(out.returncode, 0, key)
            self.assertIn(key, out.stderr)
        docs = documents("--set", "gateway.enabled=false")
        self.assertIsNone(named(docs, "BackendTLSPolicy", "munarium-server-backend-tls"))

    def test_the_explicit_opt_out_renders_plain_http(self):
        docs = documents(
            "--set", "builder.enabled=true", "--set", "tls.enabled=false",
            "--set", "tls.publicUrl=https://console.example",
        )
        for app in ("munarium-server", "munarium-builder"):
            doc = named(docs, "Deployment", app)
            env = env_lines(doc)
            self.assertIn("- { name: MUNARIUM_TLS, value: disabled }", env)
            self.assertIn('- { name: MUNARIUM_CONSOLE_PUBLIC_URL, value: "https://console.example" }', env)
            self.assertFalse([line for line in env if "MUNARIUM_TLS_" in line], app)
            self.assertNotIn("scheme: HTTPS", doc)
            self.assertNotIn("mountPath: /etc/munarium/tls", doc)
            self.assertNotIn("fsGroup", doc)
        self.assertIsNone(named(docs, "BackendTLSPolicy", "munarium-server-backend-tls"))

    def test_an_http_public_url_is_refused_with_tls(self):
        for url in ("http://console.example", "HTTP://console.example"):
            out = render("--set", f"tls.publicUrl={url}")
            self.assertNotEqual(out.returncode, 0, url)
            self.assertIn("is an http:// origin but Server serves TLS", out.stderr)
        # The explicit opt-out may name a plaintext origin; TLS with https is fine.
        self.assertEqual(render("--set", "tls.enabled=false", "--set", "tls.publicUrl=http://console.example").returncode, 0)
        ok = deployment("--set", "tls.publicUrl=https://console.example")
        self.assertIn('- { name: MUNARIUM_CONSOLE_PUBLIC_URL, value: "https://console.example" }', env_lines(ok))


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class GatewayListenerTests(unittest.TestCase):
    HTTPS = (
        "    - name: https\n"
        "      protocol: HTTPS\n"
        "      port: 443\n"
        "      tls:\n"
        "        mode: Terminate\n"
        "        certificateRefs:\n"
    )

    def gateway(self, *args: str) -> str:
        doc = named(documents(*args), "Gateway", "munarium-gateway")
        self.assertIsNotNone(doc)
        return doc

    def test_https_is_the_default_listener(self):
        for args in ((), ("--set", "gateway.tls=null"), ("--set", "gateway.tls.enabled=true")):
            doc = self.gateway(*args)
            self.assertIn(self.HTTPS, doc, args)
            self.assertIn('- { kind: Secret, name: "munarium-gateway-tls" }', doc, args)
            self.assertNotIn("protocol: HTTP\n", doc, args)
            self.assertNotIn("port: 80", doc, args)
        doc = self.gateway("--set", "gateway.tls.secretName=gw-cert")
        self.assertIn('- { kind: Secret, name: "gw-cert" }', doc)

    def test_the_https_listener_requires_a_certificate_secret(self):
        out = render("--set-string", "gateway.tls.secretName=")
        self.assertNotEqual(out.returncode, 0)
        self.assertIn("gateway.tls.secretName is required", out.stderr)

    def test_plain_http_only_by_the_explicit_opt_out(self):
        doc = self.gateway("--set", "gateway.tls.enabled=false")
        self.assertIn("    - name: http\n      protocol: HTTP\n      port: 80\n", doc)
        self.assertNotIn("HTTPS", doc)
        self.assertNotIn("certificateRefs", doc)
        # The gateway's opt-out leaves Server's TLS, and its verification, alone.
        docs = documents("--set", "gateway.tls.enabled=false")
        self.assertIsNotNone(named(docs, "BackendTLSPolicy", "munarium-server-backend-tls"))


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class GatewayRouteTests(unittest.TestCase):
    """What the gateway's route sends where, and when the gateway ends a call.

    Each case fails on the 1.6.0 chart. What Envoy Gateway makes of these
    objects needs a cluster; the chart README names the tested versions.
    """

    GRPC_MATCH = (
        "    - matches:\n"
        "        - headers:\n"
        '            - { name: content-type, type: RegularExpression, value: "application/grpc.*" }\n'
    )

    def rules(self, *args: str) -> list[str]:
        """The rules of the one route, each as rendered text, in their order."""
        doc = named(documents(*args), "HTTPRoute", "munarium-rest")
        self.assertIsNotNone(doc)
        return ["    - " + rule for rule in doc.split("\n  rules:\n", 1)[1][6:].split("\n    - ")]

    def test_grpc_and_rest_share_one_route(self):
        # With a GRPCRoute for the same host names and port, Envoy Gateway
        # sent every gRPC call to the REST port, where it failed.
        for args in ((), ("--set", "tls.enabled=false"), ("--set", "gateway.tls.enabled=false")):
            docs = documents(*args)
            routes = [d for d in docs if re.search(r"^kind: \w+Route$", d, re.M)]
            self.assertEqual(len(routes), 1, args)
            self.assertIn("\nkind: HTTPRoute\n", routes[0], args)
            rules = self.rules(*args)
            to_grpc = [r for r in rules if "port: 50051" in r]
            self.assertEqual(len(to_grpc), 1, args)
            self.assertTrue(to_grpc[0].startswith(self.GRPC_MATCH), to_grpc[0])
            # Everything else goes to the REST port, by the one rule without a match.
            rest = [r for r in rules if "matches:" not in r]
            self.assertEqual(len(rest), 1, args)
            self.assertIn("port: 8080", rest[0], args)

    def test_every_rule_names_its_time_limit(self):
        # Without one, Envoy ends the request 15 seconds after it arrived.
        for args in ((), ("--set", "gateway.requestTimeout=null")):
            rules = self.rules(*args)
            self.assertGreaterEqual(len(rules), 2)
            for rule in rules:
                self.assertRegex(rule, r'timeouts: \{ request: "[0-9a-z]+" \}', args)
                self.assertIn('timeouts: { request: "0s" }', rule, args)
        for rule in self.rules("--set", "gateway.requestTimeout=45m"):
            self.assertIn('timeouts: { request: "45m" }', rule)

    def test_a_stream_without_traffic_has_its_own_limit(self):
        def policy(*args: str) -> str:
            doc = named(documents(*args), "BackendTrafficPolicy", "munarium-stream-idle")
            self.assertIsNotNone(doc)
            self.assertIn("kind: HTTPRoute, name: munarium-rest }", doc)
            return doc

        for args in ((), ("--set", "gateway.streamIdleTimeout=null"), ("--set", "gateway.requestTimeout=45m")):
            self.assertIn('streamIdleTimeout: "3600s"', policy(*args), args)
        self.assertIn('streamIdleTimeout: "2h"', policy("--set", "gateway.streamIdleTimeout=2h"))

    def test_a_time_limit_must_be_a_duration(self):
        for key in ("requestTimeout", "streamIdleTimeout"):
            for value in ("600", "ten", "-1s", "1d", "1.5h"):
                out = render("--set-string", f"gateway.{key}={value}")
                self.assertNotEqual(out.returncode, 0, (key, value))
                self.assertIn(f'gateway.{key}: "{value}" is not a duration', out.stderr)
            self.assertNotEqual(render("--set", f"gateway.{key}=600").returncode, 0)

    def test_the_grpc_port_names_http2_only_without_tls(self):
        # TLS negotiates HTTP/2. Without it the gateway would speak HTTP/1.1.
        name = "appProtocol: kubernetes.io/h2c"
        self.assertNotIn(name, named(documents(), "Service", "munarium-server"))
        plain = named(documents("--set", "tls.enabled=false"), "Service", "munarium-server")
        self.assertIn("{ name: grpc, port: 50051, targetPort: 50051, " + name + " }", plain)
        self.assertEqual(plain.count("appProtocol"), 1)

    def test_the_backend_policy_uses_the_released_version(self):
        policy = named(documents(), "BackendTLSPolicy", "munarium-server-backend-tls")
        self.assertIn("apiVersion: gateway.networking.k8s.io/v1\n", policy)

    def test_no_gateway_objects_when_the_gateway_is_off(self):
        out = render("--set", "gateway.enabled=false")
        self.assertEqual(out.returncode, 0, out.stderr)
        for kind in ("HTTPRoute", "BackendTrafficPolicy", "BackendTLSPolicy", "Gateway", "GatewayClass"):
            self.assertNotIn(f"\nkind: {kind}\n", out.stdout)


class ComposeGatewayTests(unittest.TestCase):
    """Compose's Envoy configurations follow the same rules as the chart."""

    def test_every_route_names_its_time_limit(self):
        for name in ("envoy.yaml", "envoy-cluster.yaml"):
            text = (ROOT / "server/deploy/envoy" / name).read_text(encoding="utf-8")
            clusters = re.findall(r"^\s+cluster: (\w+)\n\s+timeout: 0s$", text, re.M)
            self.assertEqual(clusters, ["munarium_grpc", "munarium_rest"], name)
            self.assertIn("stream_idle_timeout: 3600s", text, name)


class Cluster(ThreadingHTTPServer):
    """Answers what `helm install --dry-run` asks a cluster for. `running` is
    the replica count of the Deployment that exists, or None."""

    KINDS = {
        "v1": {"services": "Service", "configmaps": "ConfigMap"},
        "apps/v1": {"deployments": "Deployment"},
        "policy/v1": {"poddisruptionbudgets": "PodDisruptionBudget"},
        "autoscaling/v2": {"horizontalpodautoscalers": "HorizontalPodAutoscaler"},
        "postgresql.cnpg.io/v1": {"clusters": "Cluster"},
        "gateway.networking.k8s.io/v1": {
            "gatewayclasses": "GatewayClass", "gateways": "Gateway",
            "httproutes": "HTTPRoute", "grpcroutes": "GRPCRoute",
            "backendtlspolicies": "BackendTLSPolicy",
        },
        "networking.k8s.io/v1": {"networkpolicies": "NetworkPolicy"},
        "gateway.envoyproxy.io/v1alpha1": {"backendtrafficpolicies": "BackendTrafficPolicy"},
    }

    def __init__(self, running: int | None):
        objects = {"/version": {"major": "1", "minor": "31", "gitVersion": "v1.31.0"}}
        groups = []
        for api, kinds in self.KINDS.items():
            group = api.rpartition("/")[0]
            if group:
                version = {"groupVersion": api, "version": api.rpartition("/")[2]}
                groups.append({"name": group, "versions": [version], "preferredVersion": version})
            objects[f"/apis/{api}" if group else f"/api/{api}"] = {
                "kind": "APIResourceList", "groupVersion": api,
                "resources": [
                    {"name": name, "kind": kind, "namespaced": name != "gatewayclasses", "verbs": ["get"]}
                    for name, kind in kinds.items()
                ],
            }
        objects["/api"] = {"kind": "APIVersions", "versions": ["v1"]}
        objects["/apis"] = {"kind": "APIGroupList", "apiVersion": "v1", "groups": groups}
        if running is not None:
            path = "/apis/apps/v1/namespaces/munarium/deployments/munarium-server"
            objects[path] = {
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {
                    "name": "munarium-server", "namespace": "munarium",
                    "labels": {"app.kubernetes.io/managed-by": "Helm"},
                    "annotations": {"meta.helm.sh/release-name": "munarium",
                                    "meta.helm.sh/release-namespace": "munarium"},
                },
                "spec": {"replicas": running},
            }

        class Answer(BaseHTTPRequestHandler):
            def do_GET(self):
                found = objects.get(self.path.split("?")[0])
                body = json.dumps(found or {"kind": "Status", "status": "Failure",
                                            "reason": "NotFound", "code": 404}).encode()
                self.send_response(200 if found else 404)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        super().__init__(("127.0.0.1", 0), Answer)

    def install(self, *args: str) -> str:
        threading.Thread(target=self.serve_forever, daemon=True).start()
        try:
            out = subprocess.run(
                [HELM, "install", "munarium", str(CHART), "--namespace", "munarium",
                 "--dry-run=server", "--disable-openapi-validation",
                 "--kube-apiserver", f"http://127.0.0.1:{self.server_port}", *BASE, *args],
                capture_output=True, text=True, encoding="utf-8", check=False,
            )
        finally:
            self.shutdown()
            self.server_close()
        if out.returncode != 0:
            raise AssertionError(out.stderr)
        return out.stdout


@unittest.skipUnless(HELM, "helm is not installed")
class ZoneTests(unittest.TestCase):
    ZONES = ["--set", "zones.enabled=true,cell.instances=3"]

    def check_spread(self, doc, app):
        self.assertIsNotNone(doc)
        self.assertEqual(doc.count("topologyKey: topology.kubernetes.io/zone"), 1)
        spread = doc.split("topologySpreadConstraints:", 1)[1]
        for line in ("maxSkew: 1", "minDomains: 2", "whenUnsatisfiable: DoNotSchedule",
                     "nodeTaintsPolicy: Honor", "matchLabelKeys: [pod-template-hash]",
                     "labelSelector: { matchLabels: { app: " + app + " } }"):
            self.assertIn(line, spread)

    def test_placement_and_disruption_budgets(self):
        docs = documents(*self.ZONES, *BUILDER, *COMPUTE, "--set",
                         "builder.replicas=2,compute.replicas=2")
        for app in ("munarium-server", "munarium-builder", "munarium-compute"):
            self.check_spread(named(docs, "Deployment", app), app)
            budget = named(docs, "PodDisruptionBudget", app)
            self.assertIn("maxUnavailable: 1", budget)
            self.assertIn("matchLabels: { app: " + app + " }", budget)
        gateway = named(docs, "Gateway", "munarium-gateway")
        self.assertIn("kind: EnvoyProxy\n      name: munarium-zone-proxy", gateway)
        proxy = named(docs, "EnvoyProxy", "munarium-zone-proxy")
        self.check_spread(proxy, "munarium-zone-proxy")
        self.assertIn("envoyDeployment:\n        replicas: 2", proxy)
        self.assertIn("envoyPDB:\n        maxUnavailable: 1", proxy)
        cell = named(docs, "Cluster", "munarium-cell-a")
        for line in ("instances: 3", "podAntiAffinityType: required",
                     "topologyKey: topology.kubernetes.io/zone", 'synchronous_commit: "on"',
                     "method: any", "number: 1", "dataDurability: required", "failoverQuorum: true"):
            self.assertIn(line, cell)

    def test_production_keeps_host_spread_and_autoscaler_floor(self):
        docs = documents(*self.ZONES, "-f", str(PRODUCTION), "--set", "gateway.enabled=false")
        pod = named(docs, "Deployment", "munarium-server")
        self.check_spread(pod, "munarium-server")
        self.assertIn("topologyKey: kubernetes.io/hostname", pod)
        self.assertIsNone(named(docs, "EnvoyProxy", "munarium-zone-proxy"))
        self.assertIn("minReplicas: 2", named(docs, "HorizontalPodAutoscaler", "munarium-server"))

    def test_unsafe_settings_refused(self):
        for args, why in [
            (["--set", "cell.instances=2"], "cell.instances"),
            (["--set", "replicas=1"], "replicas"),
            (["--set", "strategy.type=Recreate"], "Recreate"),
            (["-f", str(PRODUCTION), "--set", "autoscaling.minReplicas=1"], "autoscaling.minReplicas"),
            (BUILDER, "builder.replicas"),
            (COMPUTE, "compute.replicas"),
            ([*COMPUTE, "--set", "compute.autoscaling.enabled=true,compute.autoscaling.maxReplicas=4"],
             "compute.autoscaling.minReplicas"),
            (["--set", "topologySpreadConstraints[0].topologyKey=topology.kubernetes.io/zone"],
             "topologySpreadConstraints"),
            (["--set", "podDisruptionBudget.enabled=true,podDisruptionBudget.maxUnavailable=2"],
             "maxUnavailable"),
        ]:
            with self.subTest(args=args):
                result = render(*self.ZONES, *args)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(why, result.stderr)

    def test_missing_zones_keeps_the_old_render(self):
        for args in ([], ["-f", str(PRODUCTION)], [*BUILDER, *COMPUTE]):
            before = render(*args, "--set", "zones=null")
            after = render(*args, "--set", "zones.enabled=false")
            self.assertEqual(before.returncode, 0, before.stderr)
            self.assertEqual(after.returncode, 0, after.stderr)
            self.assertEqual(before.stdout, after.stdout)
            self.assertNotIn("failoverQuorum:", after.stdout)
            self.assertNotIn("munarium-zone-proxy", after.stdout)


@unittest.skipUnless(HELM, "helm is not installed; chart rendering unavailable")
class ScalingTests(unittest.TestCase):
    AUTO = ("-f", str(PRODUCTION))

    def test_nothing_is_rendered_without_the_values(self):
        names = ("resources", "autoscaling", "podDisruptionBudget", "topologySpreadConstraints")
        absent = [part for name in names for part in ("--set", f"{name}=null")]
        plain = render().stdout
        self.assertEqual(plain, render(*absent).stdout)
        for text in ("Autoscaler", "PodDisruptionBudget", "topologySpread", "resources:"):
            self.assertNotIn(text, plain)

    def test_the_production_profile_reserves_resources_and_spreads_the_pods(self):
        docs = documents("-f", str(PRODUCTION))
        pods = named(docs, "Deployment", "munarium-server")
        self.assertNotIn("\n  replicas:", pods)
        scaler = named(docs, "HorizontalPodAutoscaler", "munarium-server")
        self.assertIn("minReplicas: 2\n  maxReplicas: 6\n", scaler)
        for text in ('cpu: "1"', "memory: 2Gi", "memory: 4Gi", "whenUnsatisfiable: ScheduleAnyway"):
            self.assertIn(text, pods)
        spread = pods.split("topologySpreadConstraints:")[1].split("containers:")[0]
        self.assertIn("app: munarium-server", spread)
        budget = named(docs, "PodDisruptionBudget", "munarium-server")
        self.assertIn("maxUnavailable: 1", budget)
        self.assertIn("matchLabels: { app: munarium-server }", budget)

    def test_the_autoscaler_owns_the_number_of_serving_pods(self):
        docs = documents(*self.AUTO, "--set", "builder.enabled=true")
        pods = named(docs, "Deployment", "munarium-server")
        self.assertNotIn("\n  replicas:", pods)
        # It declares several processes, for the checks at the start.
        self.assertEqual(replica_env(pods), ["7"])
        self.assertIn("\n  replicas: 1\n", named(docs, "Deployment", "munarium-builder"))
        scaler = named(docs, "HorizontalPodAutoscaler", "munarium-server")
        self.assertIn("kind: Deployment, name: munarium-server", scaler)
        self.assertIn("minReplicas: 2\n  maxReplicas: 6\n", scaler)
        self.assertIn("name: cpu, target: { type: Utilization, averageUtilization: 70 }", scaler)
        bare = deployment("--set", "autoscaling.enabled=true",
                          "--set", "autoscaling.targetCPUUtilizationPercentage=0",
                          "--set", "autoscaling.metrics[0].type=Pods")
        self.assertEqual(replica_env(bare), ["6"])

    def test_an_upgrade_keeps_the_number_that_the_autoscaler_chose(self):
        for running in (2, 5):
            out = Cluster(running).install(*self.AUTO)
            pods = next(d for d in out.split("\n---\n") if "\nkind: Deployment\n" in d)
            self.assertIn(f"\n  replicas: {running}\n", pods)
        fixed = Cluster(5).install("-f", str(PRODUCTION), "--set", "autoscaling.enabled=false")
        self.assertIn("\n  replicas: 2\n", fixed)

    def test_other_metrics_and_limits_render_verbatim(self):
        docs = documents(
            *self.AUTO, "--set", "autoscaling.targetCPUUtilizationPercentage=0",
            "--set", "autoscaling.targetMemoryUtilizationPercentage=80",
            "--set", "autoscaling.metrics[0].type=Pods",
            "--set", "autoscaling.metrics[0].pods.metric.name=waiting_requests",
            "--set", "autoscaling.behavior.scaleDown.stabilizationWindowSeconds=600",
            "--set", "podDisruptionBudget.maxUnavailable=null",
            "--set", "podDisruptionBudget.minAvailable=50%",
        )
        scaler = named(docs, "HorizontalPodAutoscaler", "munarium-server")
        for text in ("name: memory, target:", "averageUtilization: 80", "name: waiting_requests",
                     "stabilizationWindowSeconds: 600"):
            self.assertIn(text, scaler)
        self.assertNotIn("name: cpu", scaler)
        budget = named(docs, "PodDisruptionBudget", "munarium-server")
        self.assertIn("minAvailable: 50%", budget)
        self.assertNotIn("maxUnavailable", budget)

    def test_settings_that_cannot_work_fail_the_render(self):
        for message, settings in (
            ("platform-v1", ("strategy.type=Recreate",)),
            ("platform-v1", ("providerReplicaCount=1",)),
            ("resources.requests.cpu", ("resources=null",)),
            ("resources.requests.memory", ("resources.requests.memory=null",
                                           "autoscaling.targetMemoryUtilizationPercentage=80")),
            ("must be at least 1", ("autoscaling.minReplicas=7",)),
            ("must be at least 1", ("autoscaling.minReplicas=0",)),
            ("needs a processor or memory target", ("autoscaling.targetCPUUtilizationPercentage=0",)),
            ("exactly one of", ("podDisruptionBudget.minAvailable=1",)),
        ):
            with self.subTest(settings=settings):
                out = render(*self.AUTO, *(p for s in settings for p in ("--set", s)))
                self.assertNotEqual(out.returncode, 0)
                self.assertIn(message, out.stderr)

    def test_the_notes_add_up_the_database_connections(self):
        def notes(*args: str) -> str:
            return " ".join(Cluster(None).install(*args).split("\nNOTES:\n")[1].split())

        default = notes()
        self.assertIn("Up to 3 Server processes", default)
        self.assertIn("at most 42 connections together.", default)
        self.assertIn("one connection for its heartbeat and up to two for its own work on tables.", default)
        self.assertIn("Server chooses a larger pool", default)
        self.assertIn("One more connection renews all its leases and is open only while a run executes.", default)
        self.assertNotIn("one more for each runbook execution", default)
        # Six serving pods and a quarter more in an update, one builder and one more.
        full = notes(*self.AUTO, "--set", "builder.enabled=true")
        self.assertIn("Up to 10 Server processes can run at the same time: 6 serving, 1 building and 3 more", full)
        self.assertIn("at most 140 connections together.", full)
        queue = notes(*self.AUTO, *COMPUTE, "--set", "builder.enabled=true")
        self.assertIn("three more for Code Mode claims and lookups on each of the 8 serving pods", queue)
        self.assertIn("8 serve requests and 2 serve seals", queue)
        self.assertIn("at most 164 connections together.", queue)
        # The work on tables passes a pooler by, so the notes count it apart.
        self.assertNotIn("With a pooler", default)
        pooled = notes("--set", "database.poolerSecretName=bouncer")
        self.assertIn("allow up to 3 connections there for each process, 4 with an audit archive.", pooled)
        self.assertIn("at most 42 connections together.", pooled)
        bounded = notes("--set", "strategy.rollingUpdate.maxSurge=0")
        self.assertIn("Up to 2 Server processes", bounded)


if __name__ == "__main__":
    os.chdir(ROOT)
    unittest.main()
