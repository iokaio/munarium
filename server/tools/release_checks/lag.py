# SPDX-License-Identifier: Apache-2.0
"""usage: lag.py PORT HOST TARGET_PORT MILLISECONDS

Passes connections on to HOST:TARGET_PORT and holds back what comes from there.
"""

import asyncio
import socket
import sys


async def main(port, host, target, delay):
    async def serve(reader, writer):
        try:
            up_reader, up_writer = await asyncio.open_connection(host, target)
        except OSError:
            writer.close()
            return
        for end in (writer, up_writer):
            end.get_extra_info("socket").setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        loop = asyncio.get_running_loop()
        waiting = asyncio.Queue()

        async def forward():
            while data := await reader.read(65536):
                up_writer.write(data)
                await up_writer.drain()

        async def receive():
            while data := await up_reader.read(65536):
                waiting.put_nowait((loop.time() + delay, data))

        async def deliver():
            # In order, and each part after its own delay.
            while True:
                due, data = await waiting.get()
                await asyncio.sleep(max(0, due - loop.time()))
                writer.write(data)
                await writer.drain()

        tasks = [asyncio.create_task(t) for t in (forward(), receive(), deliver())]
        try:
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            writer.close()
            up_writer.close()

    server = await asyncio.start_server(serve, "127.0.0.1", port)
    async with server:
        await server.serve_forever()


asyncio.run(main(int(sys.argv[1]), sys.argv[2], int(sys.argv[3]), float(sys.argv[4]) / 1000))
