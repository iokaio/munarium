# SPDX-License-Identifier: Apache-2.0
"""Exercise real models in a binary or a running container over HTTPS.

`--url` takes the listener's `https://` address and `--ca-file` the PEM CA
that signed its certificate. `--binary` generates a throwaway certificate set
with `generate_tls.py` and starts the binary with TLS on loopback.
"""
import argparse
import json
import math
import os
from pathlib import Path
import socket
import ssl
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

from generate_tls import generate


def request(base, path, context, payload=None):
    data = None if payload is None else json.dumps(payload).encode()
    req = urllib.request.Request(base + path, data=data, headers={'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=30, context=context) as response:
        return json.load(response)


def tls_context(ca_file):
    """Verify the listener's chain and host name against `ca_file` only."""
    return ssl.create_default_context(cafile=str(ca_file))


def smoke(base, precision, context):
    if not base.startswith('https://'):
        raise ValueError('the smoke test calls Lens over https:// only')
    for _ in range(120):
        try:
            ready = request(base, '/readyz', context)
            if ready:
                break
        except (OSError, ValueError, urllib.error.URLError) as error:
            # A certificate that does not verify will not start verifying.
            if isinstance(getattr(error, 'reason', error), ssl.SSLCertVerificationError):
                raise
            time.sleep(1)
    else:
        raise RuntimeError('readiness timed out')
    embed = request(base, '/v1/embeddings', context, {'model': 'gte-modernbert-base-' + precision, 'input': ['An orchard grows fruit.']})
    rerank = request(base, '/v1/rerank', context, {'model': 'gte-reranker-modernbert-base-' + precision, 'query': 'orchard fruit', 'documents': ['An orchard grows fruit.', 'A library lends books.']})
    if len(embed['data'][0]['embedding']) != 768 or len(rerank['results']) != 2 or not all(math.isfinite(r['relevance_score']) for r in rerank['results']):
        raise RuntimeError('unexpected inference result')
    print(precision + ' embedding and reranking smoke passed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument('--binary')
    group.add_argument('--url')
    parser.add_argument('--ca-file', help='PEM CA for --url; required with --url')
    parser.add_argument('--precision', choices=['int8', 'f16'], default='int8')
    args = parser.parse_args()
    if args.url:
        if not args.ca_file:
            parser.error('--url needs --ca-file')
        smoke(args.url, args.precision, tls_context(args.ca_file))
        return
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        port = listener.getsockname()[1]
    with tempfile.TemporaryDirectory() as directory:
        tls = generate(Path(directory) / 'tls', days=1)
        env = {k: v for k, v in os.environ.items() if not k.startswith('LENS_')}
        env.update(LENS_DEVICE='cpu', LENS_PORT=str(port),
                   LENS_TLS_CERT_FILE=str(tls['lens.crt']), LENS_TLS_KEY_FILE=str(tls['lens.key']))
        process = subprocess.Popen([os.path.abspath(args.binary)], env=env)
        try:
            smoke('https://localhost:' + str(port), args.precision, tls_context(tls['ca.crt']))
        finally:
            process.terminate()
            process.wait(timeout=30)


if __name__ == '__main__':
    main()
