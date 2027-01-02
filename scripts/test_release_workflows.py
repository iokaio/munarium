# SPDX-License-Identifier: Apache-2.0
import re
import tempfile
import unittest
from pathlib import Path

import yaml

from check_release_workflows import Loader, REQUIRED_UPGRADE_CHECKS, WORKER_RELEASE, inspect, inspect_upgrade_evidence, inspect_worker_release

BASE = """name: release
on:
  workflow_dispatch:
    inputs:
      publish:
        type: boolean
        default: false
permissions: {}
jobs:
  publish-candidate:
    if: ${{ inputs.publish == true && github.ref == 'refs/heads/main' }}
    permissions:
      contents: read
      id-token: write
    environment: release
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
"""


class ReleaseWorkflowTest(unittest.TestCase):
    def test_rehearsal_only_calls_manual_read_only_ci(self):
        root = Path(__file__).resolve().parents[1]
        workflows = root / '.github/workflows'
        rehearsal = workflows / 'ci-rehearsal.yml'
        doc = yaml.load(rehearsal.read_text(encoding='utf-8'), Loader=Loader)
        self.assertEqual(set(doc['on']), {'workflow_dispatch'})
        self.assertEqual(set(doc['on']['workflow_dispatch']['inputs']), {'stage'})
        calls = {job['uses'] for job in doc['jobs'].values() if 'uses' in job}
        self.assertEqual(calls, {f'./.github/workflows/{name}.yml' for name in (
            'server-ci', 'clients-ci', 'matrix-ci', 'matrix-server-contract',
            'lens-ci', 'demo-ci', 'client-planner-ci',
        )})
        for path in [rehearsal, *(root / call for call in calls)]:
            with self.subTest(workflow=path.name):
                workflow = yaml.load(path.read_text(encoding='utf-8'), Loader=Loader)
                if path != rehearsal:
                    self.assertEqual(set(workflow['on']), {'workflow_dispatch', 'workflow_call'})
                for job in workflow['jobs'].values():
                    self.assertEqual(job['permissions'], {'contents': 'read'})
                    self.assertNotIn('environment', job)
                    self.assertNotEqual(job.get('secrets'), 'inherit')
                    if path != rehearsal:
                        self.assertNotIn('uses', job)
                    for step in job.get('steps', []):
                        if 'docker/build-push-action@' in step.get('uses', ''):
                            self.assertFalse(step['with'].get('push', False))
                        self.assertNotRegex(step.get('run', ''), r'\b(docker push|cargo publish|twine upload|nuget push|gh release create)\b')

    def test_upgrade_inventory_requires_each_semantic_migration_and_tls_check(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'evidence.py'
            path.write_text('UPGRADE_CHECKS = frozenset(' + repr(set(REQUIRED_UPGRADE_CHECKS)) + ')', encoding='utf-8')
            inspect_upgrade_evidence(path)
            for missing in REQUIRED_UPGRADE_CHECKS:
                path.write_text('UPGRADE_CHECKS = frozenset(' + repr(set(REQUIRED_UPGRADE_CHECKS) - {missing}) + ')', encoding='utf-8')
                with self.subTest(missing=missing), self.assertRaises(ValueError):
                    inspect_upgrade_evidence(path)
    def check(self, text):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'server-release.yml'
            path.write_text(text, encoding='utf-8')
            inspect(path)

    def test_valid(self):
        self.check(BASE)

    def test_rejects_unsafe_changes(self):
        for before, after in [
            ('  workflow_dispatch:', '  pull_request:'),
            ('  workflow_dispatch:', '  workflow_dispatch:\non:\n  pull_request:'),
            ('  workflow_dispatch:', '  workflow_dispatch:\n  workflow_run:'),
            ('permissions: {}', 'permissions: write-all'),
            ('default: false', 'default: true'),
            ('      id-token: write', '      id-token: write\n      packages: write'),
            ('      - uses:', '      - run: echo ${{ inputs.version }}\n      - uses:'),
            ('      - uses:', '      - run: echo ${{ toJSON(github.event) }}\n      - uses:'),
            ('      - uses:', '      - uses: actions/github-script@0123456789012345678901234567890123456789\n        with:\n          script: ${{ inputs.script }}\n      - uses:'),
            ('    environment: release', '    environment: renamed'),
            ('    environment: release\n', ''),
            ('      - uses:', "      - run: echo ${{ Inputs['version'] }}\n      - uses:"),
            ('      - uses:', "      - run: echo ${{ format('{0}', inputs.version) }}\n      - uses:"),
            ('@3d3c42e5aac5ba805825da76410c181273ba90b1', '@v7'),
            ("inputs.publish == true && github.ref == 'refs/heads/main'", 'true'),
            ("inputs.publish == true && github.ref == 'refs/heads/main'", "inputs.publish == true || github.ref == 'refs/heads/main'"),
        ]:
            with self.subTest(before=before, after=after), self.assertRaises(ValueError):
                self.check(BASE.replace(before, after))

    def test_nonrelease_workflow_cannot_inherit_write_permissions(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'ci.yml'
            path.write_text('name: ci\non: push\npermissions: write-all\njobs:\n  test:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: echo ok\n', encoding='utf-8')
            with self.assertRaises(ValueError):
                inspect(path)

    def test_nonrelease_job_write_permissions_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'ci.yml'
            path.write_text("name: ci\non: push\npermissions: {}\njobs:\n  test:\n    permissions:\n      packages: write\n    runs-on: ubuntu-24.04\n    steps:\n      - run: echo ok\n        env:\n          TOKEN: ${{ secrets.TOKEN }}\n", encoding='utf-8')
            with self.assertRaises(ValueError):
                inspect(path)

    def test_server_release_keeps_required_job_dependencies(self):
        path = Path(__file__).resolve().parents[1] / '.github/workflows/server-release.yml'
        jobs = yaml.load(path.read_text(encoding='utf-8'), Loader=Loader)['jobs']
        self.assertEqual(set(jobs), {'plan', 'gates', 'build', 'assemble', 'certify', 'evidence', 'publish-candidate', 'verify-pulled', 'promote',
                                     'build-worker', 'certify-worker', 'verify-pulled-worker'})
        for name, required in {
            'build': {'plan', 'gates'},
            'assemble': {'plan', 'build'},
            'certify': {'plan', 'assemble'},
            'evidence': {'plan', 'assemble', 'certify'},
            'build-worker': {'plan', 'gates'},
            'certify-worker': {'plan', 'assemble', 'build-worker'},
            'publish-candidate': {'plan', 'assemble', 'evidence', 'certify-worker'},
            'verify-pulled': {'plan', 'assemble', 'evidence', 'publish-candidate'},
            'verify-pulled-worker': {'plan', 'assemble', 'certify-worker', 'publish-candidate'},
            'promote': {'plan', 'assemble', 'evidence', 'certify-worker', 'publish-candidate', 'verify-pulled', 'verify-pulled-worker'},
        }.items():
            self.assertEqual(set(jobs[name]['needs']), required)
        self.assertNotIn('if', jobs['plan'])
        self.assertIn('refs/heads/main', jobs['plan']['steps'][0]['run'])
        command = jobs['publish-candidate']['steps'][-1]['run']
        self.assertLess(command.index('cosign sign'), command.index('registry.py tag-signed'))
        self.assertEqual(jobs['publish-candidate']['environment'], 'release')
        self.assertEqual(jobs['promote']['environment'], 'release')
        self.assertEqual(jobs['build-worker']['if'], jobs['build']['if'])
        self.assertIn("needs.plan.outputs.source_ci_passed == 'true'", jobs['build']['if'])
        self.assertIn("needs.gates.result == 'skipped'", jobs['build']['if'])

    def check_worker(self, text):
        root = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'server-release.yml'
            path.write_text(text, encoding='utf-8')
            inspect_worker_release(path, root / 'server/deploy/publication/worker.py')

    def test_worker_release_needs_every_command(self):
        root = Path(__file__).resolve().parents[1]
        source = (root / '.github/workflows/server-release.yml').read_text(encoding='utf-8')
        self.check_worker(source)
        # A job's text ends where the next job begins.
        blocks = re.split(r'(?m)^(?=  [\w-]+:\n)', source)
        jobs = {block.split(':', 1)[0].strip(): i for i, block in enumerate(blocks)}
        for name, required in WORKER_RELEASE.items():
            block = blocks[jobs[name]]
            for command in required:
                # The first words identify the line; the rest may continue on the next one.
                line = next(x for x in block.splitlines(True)
                            if command.split(' "{image}')[0].strip()[:60] in ' '.join(x.split())
                            and ('munarium-compute' in x or 'cosign' not in x))
                for changed in (block.replace(line, '', 1),
                                block.replace(line, '          # ' + line.lstrip(), 1)):
                    with self.subTest(job=name, command=command), self.assertRaises(ValueError):
                        self.check_worker(''.join(blocks[:jobs[name]] + [changed] + blocks[jobs[name] + 1:]))
            with self.subTest(job=name, removed=True), self.assertRaises(ValueError):
                self.check_worker(''.join(blocks[:jobs[name]] + blocks[jobs[name] + 1:]))

    def test_worker_release_cannot_be_skipped_or_ignored(self):
        root = Path(__file__).resolve().parents[1]
        source = (root / '.github/workflows/server-release.yml').read_text(encoding='utf-8')
        for before, after in (
            ('      - name: Certify the worker image natively\n', '      - name: Certify the worker image natively\n        if: false\n'),
            ('      - name: Certify the worker image natively\n', '      - name: Certify the worker image natively\n        continue-on-error: true\n'),
            ('  certify-worker:\n', '  certify-worker:\n    continue-on-error: true\n'),
            ('cosign sign --yes "docker.io/iokaio/munarium-compute@$digest"', 'cosign sign --yes "docker.io/iokaio/munarium-compute@$digest" || true'),
            ('cosign sign --yes "docker.io/iokaio/munarium-compute@$digest"', 'cosign sign --yes "docker.io/iokaio/munarium@$digest"'),
            ('"BUILD_VERSION=$VERSION" \\\n            --sbom=SELECT_CATALOGERS=+rust-cargo-lock-cataloger --provenance=mode=max \\\n            --output "type=oci,dest=native-worker', '"BUILD_VERSION=1.0.0" \\\n            --sbom=SELECT_CATALOGERS=+rust-cargo-lock-cataloger --provenance=mode=max \\\n            --output "type=oci,dest=native-worker'),
            (', evidence, certify-worker]', ', evidence]'),
        ):
            self.assertEqual(source.count(before), 1, before)
            with self.subTest(after=after), self.assertRaises(ValueError):
                self.check_worker(source.replace(before, after))

    def test_credentialed_jobs_reject_other_environments(self):
        path = Path(__file__).resolve().parents[1] / '.github/workflows/server-release.yml'
        source = path.read_text(encoding='utf-8')
        for name in ('publish-candidate', 'promote'):
            start = source.index(f'  {name}:\n')
            next_job = re.search(r'\n  [\w-]+:\n', source[start + 1:])
            end = start + 1 + next_job.start() if next_job else len(source)
            block = source[start:end]
            self.assertIn('    environment: release\n', block)
            for environment in ('release-promote', 'renamed'):
                mutated = source[:start] + block.replace('    environment: release\n', f'    environment: {environment}\n') + source[end:]
                with self.subTest(job=name, environment=environment), self.assertRaisesRegex(ValueError, "requires the 'release' environment"):
                    self.check(mutated)

    def test_conditional_ancestor_requires_status_function(self):
        path = Path(__file__).resolve().parents[1] / '.github/workflows/server-release.yml'
        source = path.read_text(encoding='utf-8')
        jobs = yaml.load(source, Loader=Loader)['jobs']
        for name in ('assemble', 'certify', 'certify-worker', 'evidence', 'publish-candidate', 'verify-pulled', 'verify-pulled-worker', 'promote'):
            condition = jobs[name]['if']
            direct = jobs[name]['needs']
            self.assertTrue(condition.startswith('${{ !cancelled() && '), name)
            for dep in direct:
                self.assertIn(f"needs.{dep}.result == 'success'", condition)
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, 'status function'):
                self.check(source.replace('    if: ' + condition + '\n', '', 1))
        for name in ('publish-candidate', 'promote'):
            condition = jobs[name]['if']
            weakened = condition.replace("needs.plan.result == 'success' && ", '')
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, 'publish guard or dependency'):
                self.check(source.replace('    if: ' + condition, '    if: ' + weakened, 1))
        # A function name inside a string does not override implicit success().
        condition = jobs['assemble']['if']
        with self.assertRaisesRegex(ValueError, 'status function'):
            self.check(source.replace('    if: ' + condition, "    if: ${{ 'always()' == 'always()' }}", 1))

    def test_secret_job_requires_guard_and_environment(self):
        text = BASE.replace('      id-token: write\n', '').replace('    environment: release\n', '').replace("    if: ${{ inputs.publish == true && github.ref == 'refs/heads/main' }}\n", '').replace('      - uses:', '      - run: echo ok\n        env:\n          TOKEN: ${{ secrets.DOCKER_TOKEN }}\n      - uses:')
        with self.assertRaises(ValueError):
            self.check(text)
        with self.assertRaises(ValueError):
            self.check(text.replace('    permissions:', '    environment: release\n    permissions:'))
        self.check(text.replace('secrets.DOCKER_TOKEN', 'secrets.GITHUB_TOKEN'))

    def test_source_checks_require_step_scoped_github_token(self):
        path = Path(__file__).resolve().parents[1] / '.github/workflows/server-release.yml'
        text = path.read_text(encoding='utf-8')
        self.check(text)
        for name in ('Validate tag, reviewed baseline and exact source CI',
                     'Recheck source, archive and complete certification',
                     'Import unchanged, sign and verify the candidate',
                     'Import the worker unchanged, sign and verify it',
                     'Recheck source and evidence before authentication',
                     'Reverify the worker and move its release tags',
                     'Reverify and move release tags'):
            start = text.index('      - name: ' + name)
            end = text.find('\n      - ', start + 1)
            end = len(text) if end < 0 else end
            block = text[start:end]
            token = '          GITHUB_TOKEN: ${{ github.token }}\n'
            self.assertEqual(block.count(token), 1, name)
            for replacement in ('', '          GITHUB_TOKEN: unavailable\n'):
                mutated = text[:start] + block.replace(token, replacement) + text[end:]
                with self.subTest(step=name, missing=not replacement), self.assertRaisesRegex(ValueError, 'step-scoped GITHUB_TOKEN'):
                    self.check(mutated)

    def test_dockerhub_token_requires_guarded_environment(self):
        token = '      - run: echo configured\n        env:\n          TOKEN: ${{ secrets.DOCKERHUB_TOKEN }}\n'
        guarded = BASE.replace('      - uses:', token + '      - uses:')
        self.check(guarded)
        no_environment = guarded.replace('    environment: release\n', '').replace('      id-token: write\n', '')
        with self.assertRaises(ValueError):
            self.check(no_environment)
        no_guard = guarded.replace("    if: ${{ inputs.publish == true && github.ref == 'refs/heads/main' }}\n", '')
        with self.assertRaises(ValueError):
            self.check(no_guard)
        global_token = BASE.replace('permissions: {}\n', 'permissions: {}\nenv:\n  TOKEN: ${{ secrets.DOCKERHUB_TOKEN }}\n', 1)
        with self.assertRaises(ValueError):
            self.check(global_token)
        bracket = no_environment.replace('secrets.DOCKERHUB_TOKEN', "secrets['DOCKERHUB_TOKEN']")
        with self.assertRaises(ValueError):
            self.check(bracket)

    def test_registry_login_uses_environment_secret(self):
        path = Path(__file__).resolve().parents[1] / '.github/workflows/server-release.yml'
        jobs = yaml.load(path.read_text(encoding='utf-8'), Loader=Loader)['jobs']
        for name in ('publish-candidate', 'promote'):
            job = jobs[name]
            login = [step for step in job['steps'] if str(step.get('uses', '')).startswith('docker/login-action@')]
            self.assertEqual(len(login), 1)
            self.assertEqual(login[0]['with'], {'username': '${{ vars.DOCKERHUB_USERNAME }}', 'password': '${{ secrets.DOCKERHUB_TOKEN }}'})
            self.assertIn('DOCKERHUB_TOKEN', job['steps'][0]['env'])
            self.assertIn('DOCKERHUB_USERNAME', job['steps'][0]['env'])
        self.assertEqual(jobs['publish-candidate']['permissions'].get('id-token'), 'write')
        self.assertNotIn('id-token', jobs['promote']['permissions'])

    def test_environment_without_id_token_still_needs_guard(self):
        with self.assertRaises(ValueError):
            self.check(BASE.replace('      id-token: write\n', '').replace('    if: ${{ inputs.publish == true && github.ref == \'refs/heads/main\' }}\n', ''))


if __name__ == '__main__':
    unittest.main()
