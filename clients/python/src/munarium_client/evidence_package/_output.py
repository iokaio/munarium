# SPDX-License-Identifier: Apache-2.0
"""Publish a complete evidence ZIP without replacing an existing path."""

from __future__ import annotations

import errno
import os
import sys
from pathlib import Path
from shutil import copyfileobj
from tempfile import TemporaryDirectory
from zipfile import ZipFile

from ._format import MANIFEST, MAX_BYTES, MAX_MANIFEST_BYTES, EvidencePackageError, write_member

_LINK_UNAVAILABLE = {
    errno.EACCES,
    errno.EINVAL,
    errno.ENOSYS,
    errno.ENOTSUP,
    errno.EOPNOTSUPP,
    errno.EPERM,
    errno.EXDEV,
}


def _rename_new(source: Path, destination: Path) -> None:
    if os.name == "nt":
        os.rename(source, destination)
        return

    # POSIX rename() can overwrite. Request exclusivity from the filesystem.
    try:
        from ctypes import CDLL, get_errno
    except ImportError as error:
        raise OSError(errno.ENOTSUP, "exclusive rename is unavailable") from error

    source_name, destination_name = os.fsencode(source), os.fsencode(destination)
    if b"\0" in source_name or b"\0" in destination_name:
        raise OSError(errno.EINVAL, "path contains a NUL byte")
    libc = CDLL(None, use_errno=True)
    platform = sys.platform
    if platform == "linux" and hasattr(libc, "renameat2"):
        at_fdcwd, rename_noreplace = -100, 1
        result = libc.renameat2(at_fdcwd, source_name, at_fdcwd, destination_name, rename_noreplace)
    elif platform == "darwin" and hasattr(libc, "renamex_np"):
        rename_excl = 0x00000004
        result = libc.renamex_np(source_name, destination_name, rename_excl)
    else:
        raise OSError(errno.ENOTSUP, "exclusive rename is unavailable")
    if result != 0:
        code = get_errno()
        raise OSError(code, os.strerror(code), destination)


def _copy_and_publish(pending: Path, destination: Path) -> None:
    staged = pending.with_name("copy.zip")
    try:
        with pending.open("rb") as source:
            fd = os.open(staged, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "wb") as stream:
                copyfileobj(source, stream)
        _rename_new(staged, destination)
    except FileExistsError:
        raise
    except OSError as error:
        raise EvidencePackageError(
            f"Could not publish the package atomically without overwriting: "
            f"{error.strerror or type(error).__name__}"
        ) from error


def publish(destination: Path, files: dict[str, bytes]) -> None:
    if len(files[MANIFEST]) > MAX_MANIFEST_BYTES:
        raise EvidencePackageError("Manifest exceeds the v0 size limit (1 MiB)")
    if sum(map(len, files.values())) > MAX_BYTES:
        raise EvidencePackageError("Evidence package exceeds the v0 size limit (32 MiB)")
    with TemporaryDirectory(dir=destination.parent) as temp:
        pending = Path(temp) / "package.zip"
        fd = os.open(pending, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as stream, ZipFile(stream, "w") as archive:
            for name, data in sorted(files.items()):
                write_member(archive, name, data)
        try:
            os.link(pending, destination)
            return
        except (AttributeError, NotImplementedError):
            pass
        except OSError as error:
            if error.errno not in _LINK_UNAVAILABLE:
                raise
        _copy_and_publish(pending, destination)
