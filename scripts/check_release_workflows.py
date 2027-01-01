# SPDX-License-Identifier: Apache-2.0
"""Check release workflow triggers, credential gates, and immutable action refs.

Requires PyYAML. The accepted credential guard is deliberately exact: complex
expressions need review and a corresponding change to this checker. This does
not prove workflow commands, branch protection, or environment policy safe.
Secret-based privilege applies to release workflows; all workflows are checked
for unapproved job-level write permissions.
"""
import ast
import copy
import re
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
GUARD = "inputs.publish == true && github.ref == 'refs/heads/main'"
WRITE_ALLOWLIST = {'server-release.yml': {'publish-candidate', 'promote'}}
FORBIDDEN_EXPRESSION = re.compile(r'\binputs\b|\bgithub\s*(?:\.\s*event\b|\[\s*[\"\']event[\"\']\s*\])|\btoJSON\s*\(', re.IGNORECASE)
PIN = re.compile(r"^[\w.-]+/[\w.-]+(?:/[\w./-]+)?@[0-9a-f]{40}$")
SEMANTIC_UPGRADE_CHECKS = frozenset({
    'legacy-1024-fixture-searchable-after-upgrade',
    'semantic-768-fixture-searchable-after-upgrade',
    'legacy-1024-fixture-searchable-after-restore',
    'semantic-768-fixture-searchable-after-restore',
})
# The Code Mode worker is released with Server. Each job must run these commands
# in this order, in steps without a condition of their own. {image} is the
# repository named in worker.py.
WORKER = 'server/deploy/publication/worker.py '
WORKER_SIGNER = (
    "cosign verify --certificate-identity 'https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main' "
    "--certificate-oidc-issuer 'https://token.actions.githubusercontent.com' \"{image}@$")
WORKER_RELEASE = {
    'plan': (WORKER + 'plan ',),
    'build-worker': (
        'docker buildx build -f server/compute/Dockerfile --platform linux/amd64 ',
        '--build-arg "SOURCE_REVISION=$REVISION" --build-arg "BUILD_VERSION=$VERSION" ',
        '--sbom=SELECT_CATALOGERS=+rust-cargo-lock-cataloger --provenance=mode=max ',
        '--output "type=oci,dest=native-worker-amd64.tar" ./server'),
    'certify-worker': (WORKER + 'assemble ', WORKER + 'certify ', WORKER + 'combine ', WORKER + 'plan '),
    'publish-candidate': (
        WORKER + 'verify ', WORKER + 'candidate ', 'cosign sign --yes "{image}@$digest"',
        WORKER_SIGNER + 'digest"', WORKER + 'tag-signed ',
        'server/deploy/publication/registry.py candidate '),
    'verify-pulled-worker': (
        WORKER + 'verify ', 'test "$DIGEST" = "$expected"', WORKER_SIGNER + 'DIGEST"', WORKER + 'certify '),
    'promote': (WORKER + 'verify ', WORKER + 'promote ', 'server/deploy/publication/registry.py promote '),
}
REQUIRED_UPGRADE_CHECKS = SEMANTIC_UPGRADE_CHECKS | {
    'migration-0092-applied',
    'migration-0100-applied',
    'migration-0101-applied',
    'migration-0102-applied',
    'migration-0103-applied',
    'tls-default-refuses-plaintext',
    'tls-opt-out-starts',
}


def inspect_upgrade_evidence(path):
    tree = ast.parse(path.read_text(encoding='utf-8'))
    assignments = [node.value for node in tree.body if isinstance(node, ast.Assign)
                   and any(isinstance(t, ast.Name) and t.id == 'UPGRADE_CHECKS' for t in node.targets)]
    if (len(assignments) != 1 or not isinstance(assignments[0], ast.Call)
            or not isinstance(assignments[0].func, ast.Name)
            or assignments[0].func.id != 'frozenset' or assignments[0].keywords
            or len(assignments[0].args) != 1):
        raise ValueError(f'{path}: missing static upgrade check inventory')
    try:
        checks = ast.literal_eval(assignments[0].args[0])
    except (TypeError, ValueError) as error:
        raise ValueError(f'{path}: invalid upgrade check inventory') from error
    if not isinstance(checks, set) or not SEMANTIC_UPGRADE_CHECKS <= checks:
        raise ValueError(f'{path}: semantic upgrade evidence is incomplete')
    missing = REQUIRED_UPGRADE_CHECKS - checks
    if missing:
        raise ValueError(f'{path}: missing upgrade evidence: {", ".join(sorted(missing))}')


class Loader(yaml.SafeLoader):
    def construct_mapping(self, node, deep=False):
        result = {}
        for key_node, value_node in node.value:
            key = self.construct_object(key_node, deep=deep)
            if key in result:
                raise ValueError(f'duplicate YAML key: {key}')
            result[key] = self.construct_object(value_node, deep=deep)
        return result


Loader.yaml_implicit_resolvers = copy.deepcopy(Loader.yaml_implicit_resolvers)
for key, entries in Loader.yaml_implicit_resolvers.items():
    Loader.yaml_implicit_resolvers[key] = [x for x in entries if x[0] != 'tag:yaml.org,2002:bool']


def dependencies(job):
    value = job.get('needs', [])
    if isinstance(value, str):
        return [value]
    if isinstance(value, list) and all(isinstance(item, str) for item in value):
        return value
    raise ValueError('invalid job dependencies')


def condition_text(job):
    condition = str(job.get('if', '')).strip()
    if condition.startswith('${{') and condition.endswith('}}'):
        condition = condition[3:-2].strip()
    return condition


def check_skipped_ancestors(path, jobs):
    def has_conditional_ancestor(name, visiting):
        if name in visiting:
            raise ValueError(f'{path}: cyclic job dependencies')
        job = jobs.get(name)
        if not isinstance(job, dict):
            raise ValueError(f'{path}: unknown or invalid job {name}')
        for dep in dependencies(job):
            if dep not in jobs:
                raise ValueError(f'{path}: unknown dependency {dep}')
            if condition_text(jobs[dep]) or has_conditional_ancestor(dep, visiting | {name}):
                return True
        return False

    for name, job in jobs.items():
        if not isinstance(job, dict):
            raise ValueError(f'{path}: invalid job {name}')
        if has_conditional_ancestor(name, set()):
            condition = re.sub(r"'[^']*'|\"[^\"]*\"", '', condition_text(job))
            if not re.search(r'\b(?:always|success|failure|cancelled)\s*\(', condition, re.IGNORECASE):
                raise ValueError(f'{path}: {name} needs a status function after a conditional ancestor')


def strings(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for key, item in value.items():
            yield from strings(key)
            yield from strings(item)
    elif isinstance(value, list):
        for item in value:
            yield from strings(item)


def secret_names(value):
    pattern = r'\bsecrets\s*(?:\.\s*([\w-]+)|\[\s*[\"\']([^\"\']+)[\"\']\s*\])'
    return {(dot or bracket).upper() for text in strings(value) for dot, bracket in re.findall(pattern, text, re.IGNORECASE)}


def inspect(path):
    doc = yaml.load(path.read_text(encoding='utf-8'), Loader=Loader)
    if not isinstance(doc, dict):
        raise ValueError(f'{path}: invalid workflow')
    if doc.get('permissions') != {}:
        raise ValueError(f'{path}: workflow default permissions must be empty')
    jobs = doc.get('jobs')
    if not isinstance(jobs, dict) or not jobs:
        raise ValueError(f'{path}: jobs missing')
    def privileged(job):
        permissions = job.get('permissions', {})
        secret = bool(secret_names(job) - {'GITHUB_TOKEN'})
        return job.get('environment') is not None or permissions == 'write-all' or isinstance(permissions, dict) and permissions.get('id-token') == 'write' or secret
    release = 'release' in path.stem or 'publish' in path.stem or any((job.get('environment') is not None or isinstance(job.get('permissions'), dict) and job['permissions'].get('id-token') == 'write') for job in jobs.values() if isinstance(job, dict))
    triggers = doc.get('on')
    if release:
        if not isinstance(triggers, dict) or set(triggers) != {'workflow_dispatch'}:
            raise ValueError(f'{path}: release must be dispatch-only')
        dispatch = triggers['workflow_dispatch']
        publish = dispatch.get('inputs', {}).get('publish', {}) if isinstance(dispatch, dict) else {}
        if not isinstance(publish, dict) or publish.get('type') != 'boolean' or publish.get('default') != 'false':
            raise ValueError(f'{path}: publish must be a boolean defaulting to false')
    if release:
        if 'DOCKERHUB_TOKEN' in secret_names({key: value for key, value in doc.items() if key != 'jobs'}):
            raise ValueError(f'{path}: Docker Hub token is outside a protected job')
        check_skipped_ancestors(path, jobs)
    for name, job in jobs.items():
        if not isinstance(job, dict):
            raise ValueError(f'{path}: invalid job {name}')
        permissions = job.get('permissions', {})
        writes = permissions == 'write-all' or isinstance(permissions, dict) and any(value == 'write' for value in permissions.values())
        if writes and name not in WRITE_ALLOWLIST.get(path.name, set()):
            raise ValueError(f'{path}: {name} has unapproved write permissions')
        if release and job.get('permissions') not in ({'contents': 'read'}, {'contents': 'read', 'id-token': 'write'}):
            raise ValueError(f'{path}: {name} has unexpected permissions')
        if release and privileged(job):
            environment = job.get('environment')
            if isinstance(environment, dict):
                environment = environment.get('name')
            if environment != 'release':
                raise ValueError(f"{path}: {name} requires the 'release' environment")
            condition = condition_text(job)
            needs = dependencies(job)
            expected = ' && '.join(['!cancelled()'] + [f"needs.{dep}.result == 'success'" for dep in needs] + [GUARD]) if needs else GUARD
            if condition != expected:
                raise ValueError(f'{path}: {name} lacks the required publish guard or dependency checks')
        if release:
            for step in job.get('steps', []):
                if not isinstance(step, dict):
                    continue
                command = str(step.get('run', ''))
                checks_source = re.search(r'\bsource\.py\b|\b(?:registry|worker)\.py\s+(?:candidate|promote|tag-signed)\b', command)
                if checks_source and step.get('env', {}).get('GITHUB_TOKEN') != '${{ github.token }}':
                    raise ValueError(f'{path}: source check requires a step-scoped GITHUB_TOKEN')
                for value in (step.get('run', ''), *step.get('with', {}).values()):
                    for expression in re.findall(r'\$\{\{(.*?)\}\}', str(value), re.DOTALL):
                        if FORBIDDEN_EXPRESSION.search(expression):
                            raise ValueError(f'{path}: unsafe expression in run or with')
        uses = [job.get('uses')] + [step.get('uses') for step in job.get('steps', []) if isinstance(step, dict)]
        for ref in filter(None, uses):
            if not isinstance(ref, str) or not ((ref.startswith('./') and '..' not in ref and '@' not in ref and '${{' not in ref) or PIN.fullmatch(ref)):
                raise ValueError(f'{path}: unpinned action {ref}')


def commands(job):
    """Shell text of the steps that always run and stop the job when they fail."""
    text = []
    for step in job.get('steps', []):
        if 'if' not in step and 'continue-on-error' not in step:
            lines = str(step.get('run', '')).replace('\\\n', ' ').splitlines()
            # A comment in the middle of a continued command also ends the command.
            text += [' '.join(re.sub(r'(^|\s)#.*', '', line).split()) for line in lines]
    return '\n'.join(text) + '\n'


def inspect_worker_release(path, source):
    image = re.findall(r"^IMAGE = '([^']+)'$", source.read_text(encoding='utf-8'), re.MULTILINE)
    if len(image) != 1:
        raise ValueError(f'{source}: expected one worker repository')
    jobs = yaml.load(path.read_text(encoding='utf-8'), Loader=Loader)['jobs']
    for name, required in WORKER_RELEASE.items():
        job = jobs.get(name)
        if not isinstance(job, dict) or 'continue-on-error' in job:
            raise ValueError(f'{path}: {name} must exist and stop the release when it fails')
        text = commands(job)
        if '|| true' in text or '|| :' in text:
            raise ValueError(f'{path}: {name} ignores a failure')
        at = 0
        for command in required:
            command = command.replace('{image}', image[0])
            found = text.find(command, at)
            if found < 0:
                raise ValueError(f'{path}: {name} lacks the worker command in its place: {command}')
            at = found + len(command)
    for name, dependency in (
            ('certify-worker', 'build-worker'), ('certify-worker', 'assemble'), ('publish-candidate', 'certify-worker'),
            ('verify-pulled-worker', 'publish-candidate'), ('promote', 'verify-pulled-worker')):
        if dependency not in dependencies(jobs[name]):
            raise ValueError(f'{path}: {name} must wait for {dependency}')


def main():
    try:
        inspect_worker_release(ROOT / '.github/workflows/server-release.yml', ROOT / 'server/deploy/publication/worker.py')
        inspect_upgrade_evidence(ROOT / 'server/deploy/publication/evidence.py')
        for path in sorted((ROOT / '.github/workflows').glob('*.y*ml')):
            inspect(path)
    except (ValueError, OSError, SyntaxError, yaml.YAMLError) as error:
        print(error, file=sys.stderr)
        return 1
    print('release workflow lint: passed')
    return 0


if __name__ == '__main__':
    sys.exit(main())
