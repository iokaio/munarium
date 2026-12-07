# SPDX-License-Identifier: Apache-2.0
"""Exercise the rehearsal's reference endpoint without registry access."""
import json
import threading
import unittest
import urllib.error
import urllib.request
from http.server import HTTPServer

from semantic_stub import Handler


class StubTest(unittest.TestCase):
    def test_discovery_and_embedding_for_supported_fixtures(self):
        server = HTTPServer(('127.0.0.1', 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        base = f'http://127.0.0.1:{server.server_port}/v1'
        with urllib.request.urlopen(base + '/models') as response:
            models = json.load(response)['data']
        self.assertEqual({(m['id'], m['dimensions'], m['retrieval_model']) for m in models},
                         {(f'fixture-{dims}', dims, False) for dims in (64, 768, 1024, 4096)})
        for dims in (64, 768, 1024, 4096):
            body = json.dumps({'model': f'fixture-{dims}', 'input': ['a', 'b']}).encode()
            req = urllib.request.Request(base + '/embeddings', data=body, headers={'Content-Type': 'application/json'})
            with urllib.request.urlopen(req) as response:
                result = json.load(response)
            self.assertEqual([row['index'] for row in result['data']], [0, 1])
            self.assertTrue(all(len(row['embedding']) == dims and row['embedding'][0] == 1.0 for row in result['data']))
        bad = urllib.request.Request(base + '/embeddings', data=b'{"model":"unknown","input":["a"]}')
        with self.assertRaises(urllib.error.HTTPError):
            urllib.request.urlopen(bad)


if __name__ == '__main__':
    unittest.main()
