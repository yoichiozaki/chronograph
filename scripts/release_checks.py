"""Checks for release wheels in addition to those of the dist profile."""

from __future__ import annotations

import json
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


def musl_repair(archive: zipfile.ZipFile) -> tuple[str, str]:
    """Maturin bundles the GCC runtime on musl and adds a separate bill of materials for it."""
    libraries = [n for n in archive.namelist() if re.fullmatch(r"chronograph_vg\.libs/libgcc_s-[a-f0-9]{8}\.so\.1", n)]
    sbom = f"{verify.release_name()}.dist-info/sboms/auditwheel.cdx.json"
    if len(libraries) != 1 or sbom not in archive.namelist():
        raise ValueError("expected the musllinux libgcc repair and its SBOM")
    report = json.loads(archive.read(sbom))
    if report.get("bomFormat") != "CycloneDX" or sorted(c["name"] for c in report["components"]) != [
        "chronograph-vg",
        "libgcc",
    ]:
        raise ValueError("unexpected musllinux repair SBOM")
    return libraries[0], sbom


def check_wheel(wheel: Path, family: str, platform: str, roots: list[Path]) -> None:
    """Require the exact release target, a wheel that fits on PyPI and no build paths in its extension."""
    try:
        size = wheel.stat().st_size
        if size > PYPI_FILE_LIMIT:
            raise ValueError(f"{wheel.name}: {size} bytes exceeds the PyPI limit of {PYPI_FILE_LIMIT}")
        with zipfile.ZipFile(wheel) as archive:
            repaired = musl_repair(archive) if platform.startswith("musllinux_") else ()
            ok, details = verify.check_wheel(wheel, family, repaired=repaired)
            if not ok:
                raise ValueError(f"{wheel.name}: {details.splitlines()[0]}")
            name = verify.WHEEL_NAME.fullmatch(wheel.name)
            if name is None or name[4] != platform:
                raise ValueError(f"{wheel.name}: expected platform {platform}")
            module = next(path for path in archive.namelist() if path.endswith((".so", ".pyd")))
            binary = archive.read(module)
            if has_build_path(binary, roots):
                raise ValueError(f"{wheel.name}: build path in {module}")
            if repaired:
                library = archive.read(repaired[0])
                if Path(repaired[0]).name.encode() not in binary or not library.startswith(b"\x7fELF"):
                    raise ValueError(f"{wheel.name}: invalid libgcc repair")
                if has_build_path(library, roots):
                    raise ValueError(f"{wheel.name}: build path in {repaired[0]}")
    except (OSError, EOFError, RuntimeError, zipfile.BadZipFile, zlib.error) as e:
        raise ValueError(f"{wheel.name}: cannot read wheel: {e}") from e
