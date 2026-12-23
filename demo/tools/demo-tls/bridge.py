# SPDX-License-Identifier: Apache-2.0
"""Terminate TLS for demo fixtures that offer only an HTTP listener."""

import asyncio
from functools import partial
import ssl

FIXTURES = (
    (11434, "provider-fixture", 11434),
    (21434, "sdk-fixture", 11434),
    (8787, "semantic-fixture", 8787),
    (11435, "faults", 11435),
    (21435, "provider-fixture", 11435),
    (31434, "ollama", 11434),
    (8000, "dynamodb", 8000),
)


async def copy(reader, writer):
    while data := await reader.read(65536):
        writer.write(data)
        await writer.drain()


async def forward(reader, writer, *, host, port):
    upstream = None
    try:
        upstream_reader, upstream = await asyncio.open_connection(host, port)
        tasks = (
            asyncio.create_task(copy(reader, upstream)),
            asyncio.create_task(copy(upstream_reader, writer)),
        )
        try:
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
    except OSError:
        pass
    finally:
        if upstream is not None:
            upstream.close()
        writer.close()


async def main():
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.minimum_version = ssl.TLSVersion.TLSv1_2
    tls.load_cert_chain("/tls/tls-bridge.crt", "/tls/tls-bridge.key")
    listeners = [
        await asyncio.start_server(
            partial(forward, host=host, port=target), "0.0.0.0", port, ssl=tls
        )
        for port, host, target in FIXTURES
    ]
    await asyncio.gather(*(listener.serve_forever() for listener in listeners))


if __name__ == "__main__":
    asyncio.run(main())
