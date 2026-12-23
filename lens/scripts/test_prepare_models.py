# SPDX-License-Identifier: Apache-2.0
import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
import prepare_models
import verify_baked_models


class ModelPreparationTests(unittest.TestCase):
    def test_cache_is_verified_and_reused(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / 'seed' / 'gte-modernbert-base-int8'
            source.mkdir(parents=True)
            data = b'synthetic model'
            (source / 'model.onnx').write_bytes(data)
            sha = hashlib.sha256(data).hexdigest()
            manifest = {'served_model': 'gte-modernbert-base-int8',
                        'upstream': {'repository': 'Alibaba-NLP/gte-modernbert-base', 'revision': prepare_models.REVISIONS['gte-modernbert-base']},
                        'files': [{'path': 'model.onnx', 'size': len(data), 'sha256': sha}]}
            manifests = root / 'manifests'
            manifests.mkdir()
            (manifests / 'gte-modernbert-base-int8.json').write_text(json.dumps(manifest))
            name = ('gte-modernbert-base-int8',)
            def no_network(*args, **kwargs):
                raise AssertionError('network was used')
            with patch.object(prepare_models, 'MANIFESTS', manifests), patch.object(prepare_models, 'NAMES', name):
                prepare_models.prepare(root / 'out', root / 'cache', root / 'seed', no_network)
                self.assertEqual(len(verify_baked_models.verify(root / 'out', name)), 2)
                (source / 'model.onnx').unlink()
                prepare_models.prepare(root / 'out', root / 'cache', download=no_network)
                (root / 'out' / name[0] / 'model.onnx').write_bytes(b'corrupt')
                with self.assertRaises(ValueError):
                    verify_baked_models.verify(root / 'out', name)
                (root / 'cache' / sha).write_bytes(b'corrupt')
                with self.assertRaises(AssertionError):
                    prepare_models.prepare(root / 'out', root / 'cache', download=no_network)

    def test_manifest_path_escape_is_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            manifest = {'served_model': 'gte-modernbert-base-int8',
                        'upstream': {'repository': 'Alibaba-NLP/gte-modernbert-base', 'revision': prepare_models.REVISIONS['gte-modernbert-base']},
                        'files': [{'path': '../bad', 'size': 1, 'sha256': 'a' * 64}]}
            (root / 'gte-modernbert-base-int8.json').write_text(json.dumps(manifest))
            with patch.object(prepare_models, 'MANIFESTS', root):
                with self.assertRaises(ValueError):
                    prepare_models.listing('gte-modernbert-base-int8')

if __name__ == '__main__':
    unittest.main()
