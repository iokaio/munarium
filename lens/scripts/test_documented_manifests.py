# SPDX-License-Identifier: Apache-2.0
"""Keep documented model-manifest hashes aligned with LF repository bytes."""
import hashlib
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class DocumentedManifestTests(unittest.TestCase):
    def test_all_documented_model_manifest_digests(self):
        manifests = ROOT / 'docs/design/gte-manifests'
        digests = {}
        for path in manifests.glob('*.json'):
            data = path.read_bytes()
            self.assertNotIn(b'\r\n', data, f'{path} must use LF bytes')
            digests[path.stem] = hashlib.sha256(data).hexdigest()
        self.assertEqual(len(digests), 4)
        runtime = (ROOT / 'docs/design/model-runtime.md').read_text(encoding='utf-8')
        for name, digest in digests.items():
            row = next(line for line in runtime.splitlines() if f'`{name}`' in line)
            self.assertEqual(re.findall(r'\b[a-f0-9]{64}\b', row), [digest])
        guide = (ROOT / 'docs/guides/local-development.md').read_text(encoding='utf-8')
        documented = re.findall(r'\b[a-f0-9]{64}\b', guide)
        self.assertTrue(documented)
        self.assertTrue(set(documented) <= set(digests.values()))
        self.assertIn(digests['gte-modernbert-base-int8'], documented)
        self.assertIn(digests['gte-reranker-modernbert-base-int8'], documented)
        for path in (ROOT / 'docs').rglob('*.md'):
            lines = path.read_text(encoding='utf-8').splitlines()
            for index, line in enumerate(lines):
                context = '\n'.join(lines[max(0, index - 5):index + 1]).lower()
                if 'manifest' in context:
                    for digest in re.findall(r'(?<!sha256:)\b[a-f0-9]{64}\b', line):
                        self.assertIn(digest, digests.values(), f'{path}:{index + 1}')


if __name__ == '__main__':
    unittest.main()
