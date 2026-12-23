# SPDX-License-Identifier: Apache-2.0
"""Fetch and verify the pinned Microsoft ONNX Runtime NuGet package at build time."""
import argparse
import hashlib
from pathlib import Path
import subprocess
import tempfile
import urllib.request
import zipfile
import xml.etree.ElementTree as ET

VERSION = "1.31.0"
PACKAGES = {
    "cpu": ("microsoft.ml.onnxruntime", "7e35fdb4f5adb62f01e60798e2e5ed05108f5fbbe1cca03fbcc37903cf7c5e3b"),
    "cuda": ("microsoft.ml.onnxruntime.gpu.linux", "7cd256a2b6a0713a55bbb7f60b175ff004d462d56a07572a15a2ed07456514d7"),
}
FILES = {
    ("cpu", "win-x64"): ("onnxruntime.dll", "onnxruntime_providers_shared.dll"),
    ("cpu", "linux-x64"): ("libonnxruntime.so", "libonnxruntime_providers_shared.so"),
    ("cpu", "linux-arm64"): ("libonnxruntime.so", "libonnxruntime_providers_shared.so"),
    ("cuda", "linux-x64"): ("libonnxruntime.so", "libonnxruntime_providers_shared.so", "libonnxruntime_providers_cuda.so"),
}


def install(kind, platform, output, package=None, verify_signature=False, save_package=None):
    if (kind, platform) not in FILES:
        raise ValueError("unsupported runtime platform")
    name, expected = PACKAGES[kind]
    with tempfile.TemporaryDirectory(prefix="lens-ort-") as temporary:
        archive = Path(temporary) / f"{name}.{VERSION}.nupkg"
        if package is None:
            url = f"https://api.nuget.org/v3-flatcontainer/{name}/{VERSION}/{name}.{VERSION}.nupkg"
            with urllib.request.urlopen(url, timeout=180) as source, archive.open("wb") as target:
                while chunk := source.read(1024 * 1024):
                    target.write(chunk)
        else:
            archive.write_bytes(Path(package).read_bytes())
        with archive.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        if digest != expected:
            raise ValueError("native runtime package SHA-256 mismatch")
        if verify_signature:
            subprocess.run(["dotnet", "nuget", "verify", str(archive), "--all"], check=True)
        with zipfile.ZipFile(archive) as source:
            entries = [name for name in source.namelist() if name.lower().endswith('.nuspec')]
            if len(entries) != 1:
                raise ValueError("invalid package metadata")
            metadata = ET.fromstring(source.read(entries[0]))
            fields = {element.tag.split('}')[-1]: element.text for element in metadata.iter()}
            if fields.get('id', '').lower() != name or fields.get('version') != VERSION:
                raise ValueError("native runtime package identity mismatch")
            output = Path(output)
            output.mkdir(parents=True, exist_ok=True)
            for filename in FILES[(kind, platform)]:
                data = source.read(f"runtimes/{platform}/native/{filename}")
                (output / filename).write_bytes(data)
            (output / "ThirdPartyNotices.txt").write_bytes(source.read("ThirdPartyNotices.txt"))
            (output / "ONNXRUNTIME_LICENSE").write_bytes(source.read("LICENSE"))
        if save_package is not None:
            Path(save_package).write_bytes(archive.read_bytes())
        print(f"Verified Microsoft ONNX Runtime {VERSION} {kind}/{platform}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kind", choices=PACKAGES, required=True)
    parser.add_argument("--platform", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--package", help="already downloaded pinned nupkg")
    parser.add_argument("--verify-signature", action="store_true")
    parser.add_argument("--save-package", help="save the verified package for an image build")
    args = parser.parse_args()
    install(args.kind, args.platform, args.output, args.package, args.verify_signature, args.save_package)


if __name__ == "__main__":
    main()
