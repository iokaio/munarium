# SPDX-License-Identifier: Apache-2.0
"""Replace WASI errno calls with local ENOSYS functions at the same indices."""
from io import BytesIO
from pathlib import Path


def u32(stream):
    value = 0
    for shift in range(0, 35, 7):
        b = stream.read(1)[0]
        value |= (b & 127) << shift
        if b < 128:
            return value
    raise ValueError("invalid integer")


def enc(n):
    return bytes([n]) if n < 128 else bytes([128 | (n & 127)]) + enc(n >> 7)


def vec(data):
    return enc(len(data)) + data


def read_vec(stream):
    return stream.read(u32(stream))


def localize(raw):
    src = BytesIO(raw)
    out = bytearray(src.read(8))
    types, bodies = [], []
    while section := src.read(1):
        data = read_vec(src)
        s = BytesIO(data)
        if section == b"\x02":
            for _ in range(u32(s)):
                module, name = read_vec(s), read_vec(s)
                if module != b"wasi_snapshot_preview1" or s.read(1) != b"\0":
                    raise ValueError((module, name))
                types.append(enc(u32(s)))
                # proc_exit cannot return. All other WASI preview1 calls return errno.
                bodies.append(vec(b"\0\0\x0b" if name == b"proc_exit" else b"\0\x41\x34\x0b"))
            continue
        if section in (b"\x03", b"\x0a"):
            prefix = types if section == b"\x03" else bodies
            data = enc(u32(s) + len(prefix)) + b"".join(prefix) + s.read()
        out += section + vec(data)
    return out


Path("/out").mkdir()
for path in Path("/raw").iterdir():
    (Path("/out") / path.name).write_bytes(localize(path.read_bytes()))
