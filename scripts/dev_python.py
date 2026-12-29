"""Runs Python with a debug build of the package, to try a change or to run one file of tests:

    python scripts/dev_python.py -m unittest discover -s tests/python -t tests/python -p test_rdf.py

The build takes about a minute with two jobs and less than 2 GB of memory, where a wheel is a release build. The
package goes to `build/devpkg`, where this Python finds it before an installed one. So run the script with the
Python of an environment that has what the tests need (`requirements-test.txt`), and not with `-I`, which takes
that away. A debug build is several times slower: measure and release with a wheel.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify

ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ROOT / "build" / "devpkg"


def assemble(library: Path, packages: Path) -> None:
    """Puts the Python files and the extension module together as an importable package, with the metadata by
    which other packages find its entry points."""
    for package in verify.PY_PACKAGES:
        target = packages / Path(package).name
        shutil.rmtree(target, ignore_errors=True)
        shutil.copytree(ROOT / package, target, ignore=shutil.ignore_patterns("__pycache__"))
    shutil.copy2(library, packages / "chronograph" / ("_native.pyd" if os.name == "nt" else "_native.abi3.so"))
    metadata = packages / "chronograph_dev.dist-info"
    metadata.mkdir(exist_ok=True)
    (metadata / "METADATA").write_text("Metadata-Version: 2.1\nName: chronograph-dev\nVersion: 0\n", encoding="utf-8")
    (metadata / "entry_points.txt").write_text(verify.entry_points_text(), encoding="utf-8")


def main(arguments: list[str]) -> int:
    env, _ = verify.toolchain_environment()
    # As maturin does: no libpython link for an extension module.
    env.update(PYO3_BUILD_EXTENSION_MODULE="1", PYO3_PYTHON=sys.executable)
    for name, value in (("CARGO_BUILD_JOBS", "2"), ("CARGO_PROFILE_DEV_DEBUG", "0")):  # no symbols for a debugger
        env.setdefault(name, value)
    built = subprocess.run(["cargo", "build", "--locked", "-p", "chronograph-python"], cwd=ROOT, env=env)
    if built.returncode != 0:
        return built.returncode
    debug = Path(env.get("CARGO_TARGET_DIR", ROOT / "target")) / "debug"
    names = ("lib_native.so", "lib_native.dylib", "_native.dll")
    assemble(next(debug / name for name in names if (debug / name).exists()), PACKAGES)
    # Of several paths the first one counts.
    paths = [str(PACKAGES), *filter(None, [os.environ.get("PYTHONPATH")])]
    env = dict(os.environ, PYTHONPATH=os.pathsep.join(paths))
    return subprocess.run([sys.executable, *arguments], env=env).returncode


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
