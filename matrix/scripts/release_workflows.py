# SPDX-License-Identifier: Apache-2.0
"""Fail closed on dangerous release workflow triggers and credentials."""
import re
import sys
from pathlib import Path

import yaml


class Loader(yaml.BaseLoader):
    pass


def mapping(loader, node):
    result = {}
    for key_node, value_node in node.value:
        key = loader.construct_object(key_node)
        if key in result:
            raise ValueError(f"duplicate YAML key: {key}")
        result[key] = loader.construct_object(value_node)
    return result


Loader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, mapping)
PIN = re.compile(r"^[^@\s]+@[0-9a-f]{40}$")


def references_secrets(value, pattern=r"(?i)\bsecrets\s*\."):
    if isinstance(value, dict):
        return any(references_secrets(k, pattern) or references_secrets(v, pattern) for k, v in value.items())
    if isinstance(value, list):
        return any(references_secrets(item, pattern) for item in value)
    return isinstance(value, str) and bool(re.search(pattern, value))


def publish_gate(value):
    condition = str(value).strip()
    if condition.startswith('${{') and condition.endswith('}}'):
        condition = condition[3:-2].strip()
    # Restrict the grammar: the first conjunct must be the boolean input itself.
    # Reject disjunction, even inside later clauses, rather than trying to parse
    # the Actions expression language as Python.
    if '||' in condition:
        return False
    clauses = condition.split('&&')
    return clauses[0].strip() == 'inputs.publish' and all(c.strip() for c in clauses[1:])


def check(text, release):
    doc = yaml.load(text, Loader=Loader)
    if not isinstance(doc, dict):
        raise ValueError("workflow must be a mapping")
    errors = []
    jobs = doc.get("jobs", {})
    if not isinstance(jobs, dict):
        raise ValueError("jobs must be a mapping")
    triggers = doc.get("on")
    dispatch = triggers.get("workflow_dispatch", {}) if isinstance(triggers, dict) else {}
    inputs = dispatch.get("inputs", {}) if isinstance(dispatch, dict) else {}
    release = release or (isinstance(inputs, dict) and "publish" in inputs)
    if release:
        if not isinstance(triggers, dict) or set(triggers) != {"workflow_dispatch"}:
            errors.append("release must use workflow_dispatch only")
        if doc.get("permissions") != {}:
            errors.append("release workflow permissions must be empty")
    for name, job in jobs.items():
        if not isinstance(job, dict):
            errors.append(f"{name}: job must be a mapping")
            continue
        permissions = job.get("permissions", {})
        privileged = ("environment" in job or permissions == "write-all" or
                      (isinstance(permissions, dict) and any(v == "write" for v in permissions.values())) or
                      references_secrets(job) or references_secrets(doc.get("env", {})))
        token_pattern = r"(?i)\bsecrets\s*\.\s*DOCKERHUB_TOKEN\b"
        uses_dockerhub_token = references_secrets(job, token_pattern) or references_secrets(doc.get("env", {}), token_pattern)
        if (release and privileged) or uses_dockerhub_token:
            environment = job.get("environment")
            if isinstance(environment, dict):
                environment = environment.get("name")
            if environment != "release":
                errors.append(f"{name}: privileged job must use environment release")
            if not publish_gate(job.get("if", "")):
                errors.append(f"{name}: privileged job must require inputs.publish")
        uses = [job.get("uses")] + [s.get("uses") for s in job.get("steps", []) if isinstance(s, dict)]
        if release and name == 'verify-pulled':
            scripts = [s.get('run', '') for s in job.get('steps', []) if isinstance(s, dict)]
            if not any('python3 scripts/release/verify_signature.py ' in script for script in scripts) or any('cosign verify' in script for script in scripts):
                errors.append(f'{name}: must use the shared signature verifier')
        for action in uses:
            if action and not action.startswith("./") and not PIN.fullmatch(action):
                errors.append(f"{name}: action is not pinned to a full SHA: {action}")
    return errors


def main():
    failed = False
    for path in sorted(Path('.github/workflows').glob('*.y*ml')):
        try:
            errors = check(path.read_text(encoding='utf-8'), 'release' in path.stem.lower())
        except (ValueError, yaml.YAMLError) as exc:
            errors = [str(exc)]
        for error in errors:
            print(f"{path}: {error}")
            failed = True
    return int(failed)


if __name__ == '__main__':
    sys.exit(main())
