"""Checks for release wheels in addition to those of the dist profile."""

from __future__ import annotations

import re
import zipfile
import zlib
from pathlib import Path

import verify

PYPI_FILE_LIMIT = 100 * 1024 * 1024
BUILD_PATHS = (b"/home/", b"/users/", b"/root/", b"/tmp/", b"/var/folders/", b"/github/workspace/", b"/__w/")


def has_build_path(binary: bytes, roots: list[Path]) -> bool:
    # Windows paths can use either separator and can be wide strings.
    data = binary.replace(b"\0", b"").replace(b"\\", b"/").lower()
    prefixes = [str(root).encode().replace(b"\\", b"/").lower() for root in roots]
    # A drive letter alone is common in machine code; require a directory after it.
    return any(path in data for path in (*BUILD_PATHS, *prefixes)) or re.search(rb"[a-z]:/[\w .-]+/", data) is not None


def check_wheel(wheel: Path, family: str, platform: str, roots: list[Path]) -> None:
    """Require the exact release target, a wheel that fits on PyPI and no build paths in its extension."""
    try:
        size = wheel.stat().st_size
        if size > PYPI_FILE_LIMIT:
            raise ValueError(f"{wheel.name}: {size} bytes exceeds the PyPI limit of {PYPI_FILE_LIMIT}")
        ok, details = verify.check_wheel(wheel, family)
        if not ok:
            raise ValueError(f"{wheel.name}: {details.splitlines()[0]}")
        name = verify.WHEEL_NAME.fullmatch(wheel.name)
        if name is None or name[4] != platform:
            raise ValueError(f"{wheel.name}: expected platform {platform}")
        # verify.check_wheel has established that there is exactly one extension.
        with zipfile.ZipFile(wheel) as archive:
            module = next(path for path in archive.namelist() if path.endswith((".so", ".pyd")))
            if has_build_path(archive.read(module), roots):
                raise ValueError(f"{wheel.name}: build path in {module}")
    except (OSError, EOFError, RuntimeError, zipfile.BadZipFile, zlib.error) as e:
        raise ValueError(f"{wheel.name}: cannot read wheel: {e}") from e
