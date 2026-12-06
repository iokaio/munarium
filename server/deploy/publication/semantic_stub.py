# SPDX-License-Identifier: Apache-2.0
"""Deterministic, non-model embedding endpoint for the upgrade rehearsal."""
import json
from http.server import BaseHTTPRequestHandler, HTTPServer

MODELS = {'fixture-64': 64, 'fixture-768': 768, 'fixture-1024': 1024, 'fixture-4096': 4096}


class Handler(BaseHTTPRequestHandler):
    def reply(self, value, status=200):
        data = json.dumps(value).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path != '/v1/models':
            self.reply({'code': 'not_found'}, 404)
            return
        self.reply({'object': 'list', 'data': [
            {'id': name, 'object': 'model', 'stage': 'embedding', 'backend': 'reference',
             'retrieval_model': False, 'dimensions': dims}
            for name, dims in MODELS.items()
        ]})

    def do_POST(self):
        if self.path != '/v1/embeddings':
            self.reply({'code': 'not_found'}, 404)
            return
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        model = request.get('model')
        inputs = request.get('input')
        if model not in MODELS or not isinstance(inputs, list) or not inputs:
            self.reply({'code': 'invalid_request'}, 400)
            return
        vector = [1.0] + [0.0] * (MODELS[model] - 1)
        self.reply({'object': 'list', 'model': model,
                    'data': [{'object': 'embedding', 'index': i, 'embedding': vector}
                             for i, _ in enumerate(inputs)],
                    'usage': {'prompt_tokens': len(inputs), 'total_tokens': len(inputs)}})

    def log_message(self, *_args):
        pass


if __name__ == '__main__':
    HTTPServer(('0.0.0.0', 8787), Handler).serve_forever()
