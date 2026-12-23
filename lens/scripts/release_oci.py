# SPDX-License-Identifier: Apache-2.0
"""Assemble and verify a two-platform OCI layout without registry credentials."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sys

DIGEST = re.compile(r"sha256:([0-9a-f]{64})\Z")
INDEX = "application/vnd.oci.image.index.v1+json"
MANIFEST = "application/vnd.oci.image.manifest.v1+json"
SOURCE = 'https://github.com/iokaio/munarium-lens'


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def read_blob(layout, descriptor):
    match = DIGEST.fullmatch(descriptor.get("digest", ""))
    if not match:
        raise ValueError("invalid digest")
    data = (layout / "blobs" / "sha256" / match[1]).read_bytes()
    if hashlib.sha256(data).hexdigest() != match[1] or len(data) != descriptor.get("size"):
        raise ValueError("blob digest or size mismatch")
    return data


def verify_layer(layout, descriptor):
    match = DIGEST.fullmatch(descriptor.get('digest', ''))
    if not match:
        raise ValueError('invalid digest')
    expected_size = descriptor.get('size')
    if not isinstance(expected_size, int) or expected_size < 0:
        raise ValueError('invalid layer size')
    digest, size = hashlib.sha256(), 0
    with (layout / 'blobs' / 'sha256' / match[1]).open('rb') as stream:
        while chunk := stream.read(1024 * 1024):
            size += len(chunk)
            digest.update(chunk)
    if size != expected_size or digest.hexdigest() != match[1]:
        raise ValueError('blob digest or size mismatch')


def image_manifest(layout, descriptor, arch):
    if descriptor.get("mediaType") != MANIFEST:
        raise ValueError("expected an OCI image manifest")
    manifest = json.loads(read_blob(layout, descriptor))
    if manifest.get("schemaVersion") != 2:
        raise ValueError("invalid OCI manifest")
    config = json.loads(read_blob(layout, manifest["config"]))
    if config.get("os") != "linux" or config.get("architecture") != arch:
        raise ValueError("wrong image platform")
    if config.get('config', {}).get('Labels', {}).get('org.opencontainers.image.source') != SOURCE:
        raise ValueError('image source label does not link to the Lens repository')
    for layer in manifest["layers"]:
        verify_layer(layout, layer)
    return manifest


def one_platform(layout, arch):
    root = json.loads((layout / "index.json").read_bytes())
    descriptors = root["manifests"]
    if root.get("schemaVersion") != 2 or len(descriptors) != 1:
        raise ValueError("expected one image per platform layout")
    descriptor = descriptors[0]
    image_manifest(layout, descriptor, arch)
    return {"mediaType": MANIFEST, "digest": descriptor["digest"], "size": descriptor["size"],
            "platform": {"os": "linux", "architecture": arch}}


def verify_cuda(layout, expected=None):
    root = json.loads((layout / 'index.json').read_bytes())
    if root.get('schemaVersion') != 2 or len(root.get('manifests', [])) != 1:
        raise ValueError('expected one CUDA image')
    descriptor = root['manifests'][0]
    digest = descriptor.get('digest', '')
    if expected is not None and digest != expected:
        raise ValueError('CUDA image digest mismatch')
    if descriptor.get('annotations', {}).get('org.opencontainers.image.ref.name') != 'release':
        raise ValueError('CUDA image reference mismatch')
    image_manifest(layout, descriptor, 'amd64')
    return digest


def assemble(amd, arm, destination):
    descriptors = [one_platform(amd, "amd64"), one_platform(arm, "arm64")]
    if destination.exists():
        raise ValueError("destination already exists")
    blobs = destination / "blobs" / "sha256"
    blobs.mkdir(parents=True)
    for source in (amd, arm):
        for path in (source / "blobs" / "sha256").iterdir():
            if not re.fullmatch(r"[0-9a-f]{64}", path.name) or not path.is_file():
                raise ValueError("unexpected OCI blob")
            target = blobs / path.name
            if target.exists() and target.read_bytes() != path.read_bytes():
                raise ValueError("conflicting OCI blobs")
            if not target.exists():
                shutil.copyfile(path, target)
    index_data = encode({"schemaVersion": 2, "mediaType": INDEX, "manifests": descriptors})
    digest = hashlib.sha256(index_data).hexdigest()
    (blobs / digest).write_bytes(index_data)
    (destination / "oci-layout").write_bytes(encode({"imageLayoutVersion": "1.0.0"}))
    root = {"schemaVersion": 2, "manifests": [{"mediaType": INDEX, "digest": "sha256:" + digest,
            "size": len(index_data), "annotations": {"org.opencontainers.image.ref.name": "release"}}]}
    (destination / "index.json").write_bytes(encode(root))
    verify(destination, "sha256:" + digest)
    return "sha256:" + digest


def verify(layout, expected):
    root = json.loads((layout / "index.json").read_bytes())
    entries = root["manifests"]
    if (root.get("schemaVersion") != 2 or len(entries) != 1
            or entries[0].get("digest") != expected or entries[0].get("mediaType") != INDEX
            or entries[0].get("annotations", {}).get("org.opencontainers.image.ref.name") != "release"):
        raise ValueError("index identity mismatch")
    index = json.loads(read_blob(layout, entries[0]))
    if index.get("schemaVersion") != 2 or index.get("mediaType") != INDEX:
        raise ValueError("invalid OCI index")
    manifests = index["manifests"]
    if len(manifests) != 2:
        raise ValueError("expected two platforms")
    seen = set()
    for descriptor in manifests:
        platform = descriptor["platform"]
        arch = platform.get("architecture")
        if platform.get("os") != "linux" or arch not in ("amd64", "arm64") or arch in seen:
            raise ValueError("unexpected platform")
        seen.add(arch)
        image_manifest(layout, descriptor, arch)


def main():
    if len(sys.argv) == 5 and sys.argv[1] == "assemble":
        digest = assemble(Path(sys.argv[2]), Path(sys.argv[3]), Path(sys.argv[4]))
        print(digest)
        if os.getenv("GITHUB_OUTPUT"):
            with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
                out.write(f"digest={digest}\n")
    elif len(sys.argv) == 4 and sys.argv[1] == "verify":
        verify(Path(sys.argv[2]), sys.argv[3])
        print("OCI layout verified")
    elif len(sys.argv) in (3, 4) and sys.argv[1] == 'verify-cuda':
        digest = verify_cuda(Path(sys.argv[2]), sys.argv[3] if len(sys.argv) == 4 else None)
        print(digest)
        if os.getenv('GITHUB_OUTPUT'):
            with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as out:
                out.write(f'cuda_digest={digest}\n')
    else:
        raise ValueError("usage: release_oci.py assemble AMD ARM OUT | verify LAYOUT DIGEST")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, json.JSONDecodeError) as error:
        print(f"OCI validation failed: {error}", file=sys.stderr)
        sys.exit(1)
