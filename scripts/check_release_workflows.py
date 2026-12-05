# SPDX-License-Identifier: Apache-2.0
"""Check release workflow triggers, credential gates, and immutable action refs.

Requires PyYAML. The accepted credential guard is deliberately exact: complex
expressions need review and a corresponding change to this checker. This does
not prove workflow commands, branch protection, or environment policy safe.
"""
import copy
import re
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
GUARD = "inputs.publish == true && github.ref == 'refs/heads/main'"
PIN = re.compile(r"^[\w.-]+/[\w.-]+(?:/[\w./-]+)?@[0-9a-f]{40}$")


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
        return job.get('environment') is not None or permissions == 'write-all' or isinstance(permissions, dict) and permissions.get('id-token') == 'write'
    release = 'release' in path.stem or 'publish' in path.stem or any(privileged(job) for job in jobs.values() if isinstance(job, dict))
    triggers = doc.get('on')
    if release:
        if not isinstance(triggers, dict) or set(triggers) != {'workflow_dispatch'}:
            raise ValueError(f'{path}: release must be dispatch-only')
        dispatch = triggers['workflow_dispatch']
        publish = dispatch.get('inputs', {}).get('publish', {}) if isinstance(dispatch, dict) else {}
        if not isinstance(publish, dict) or publish.get('type') != 'boolean' or publish.get('default') != 'false':
            raise ValueError(f'{path}: publish must be a boolean defaulting to false')
    for name, job in jobs.items():
        if not isinstance(job, dict):
            raise ValueError(f'{path}: invalid job {name}')
        if release and job.get('permissions') not in ({'contents': 'read'}, {'contents': 'read', 'id-token': 'write'}):
            raise ValueError(f'{path}: {name} has unexpected permissions')
        if release and privileged(job):
            condition = str(job.get('if', '')).strip()
            if condition.startswith('${{') and condition.endswith('}}'):
                condition = condition[3:-2].strip()
            if condition != GUARD:
                raise ValueError(f'{path}: {name} lacks the required publish guard')
        if release and any(re.search(r'\$\{\{(?:(?!\}\}).)*\binputs\b', str(step.get('run', '')), re.IGNORECASE | re.DOTALL) for step in job.get('steps', []) if isinstance(step, dict)):
            raise ValueError(f'{path}: inputs must reach shell through environment')
        uses = [job.get('uses')] + [step.get('uses') for step in job.get('steps', []) if isinstance(step, dict)]
        for ref in filter(None, uses):
            if not isinstance(ref, str) or not ((ref.startswith('./') and '..' not in ref and '@' not in ref and '${{' not in ref) or PIN.fullmatch(ref)):
                raise ValueError(f'{path}: unpinned action {ref}')


def main():
    try:
        for path in sorted((ROOT / '.github/workflows').glob('*.y*ml')):
            inspect(path)
    except (ValueError, OSError, yaml.YAMLError) as error:
        print(error, file=sys.stderr)
        return 1
    print('release workflow lint: passed')
    return 0


if __name__ == '__main__':
    sys.exit(main())
