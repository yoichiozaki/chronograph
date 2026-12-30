"""Build and check release candidates, never publish. See docs/release-checklist.md."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
import tomllib
from pathlib import Path

import verify

ROOT = verify.ROOT
PARTS = ROOT / "build" / "candidate"
SOURCE = PARTS / "source"
RUST = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
MATURIN = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["build-system"]["requires"][0]
PYTHONS = {"abi3": "3.11.18", "cp314t": "3.14.11t", "abi3t": "3.15.3t"}
IMAGES = {
    "manylinux_2_28_x86_64": "277f0f39fe27975b3e40beaab66f459089f574bd0429b84baa319052a9fada8a",
    "manylinux_2_28_aarch64": "26d6f1dc5123defd732bff3c3684b6b641176f73f1fedd14bf232193169de671",
    "musllinux_1_2_x86_64": "5fdd4aec2d1a380ca260a4de3be54caefd5630548d7c1cf1fdeec3d9226d9d7e",
    "musllinux_1_2_aarch64": "7181a1cba349a129528a5c38e6a5444c433817d136af19be11bd634b7a2fbdf6",
}
PLATFORMS = (*IMAGES, "macosx_11_0_arm64", "macosx_11_0_x86_64", "win_amd64", "win_arm64")
UV = "ghcr.io/astral-sh/uv@sha256:63f073253f2826c7776cfd6072c08003422c4ada0ed87c7edc734ad2358f2c7f"
ALMA = "almalinux:8@sha256:768bedc30fe0a536adb0a65d2eddb7caad364e514fbddd0ae9e026975f590342"
DEBIAN = "debian:bullseye-slim@sha256:e5b6442dd2e9684cf5e87d8338b5968f3b348636fc0be6d7850a381e3731a2bd"
ALPINE = "alpine:3.21@sha256:bc21487101ae47172509130ee1092cc273a831968d64b617776d1f69c81e42ab"
SLIM = "python:3.13.18-slim-bookworm@sha256:e7eb637a371cde6969075753238611dfda78dc9eeea4b5790708ebf4f1addee7"
PIP = "pip==26.3.1"
TWINE = "twine==7.0.0"
ABI_AUDIT = "abi3audit==0.0.27"
AUDITWHEEL = "auditwheel==6.8.2"
GIL_315 = "3.15.3"


def run(*args: str | Path, cwd: Path = ROOT) -> None:
    subprocess.run(args, cwd=cwd, check=True)


def output(*args: str | Path) -> str:
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def record(directory: Path, **details: object) -> None:
    tools = {"rustc": output("rustc", "-V"), "cargo": output("cargo", "-V"), "uv": output("uv", "-V")}
    if tools["rustc"].split()[1] != RUST or tools["uv"].split()[1] != "0.14.0":
        raise ValueError(tools)
    files = {p.name: digest(p) for p in directory.iterdir() if not p.name.startswith(".")}
    data = {"commit": output("git", "rev-parse", "HEAD"), **tools, "backend": MATURIN, "files": files, **details}
    (directory / "build.json").write_text(json.dumps(data, indent=2), encoding="utf-8")


def source() -> None:
    SOURCE.mkdir(parents=True)
    run("uv", "build", "--sdist", "--out-dir", SOURCE)
    (sdist,) = SOURCE.glob("*.tar.gz")
    run("cargo", "package", "--locked", "-p", "chronograph-core", "--target-dir", PARTS / "cargo")
    crate = SOURCE / f"chronograph-core-{verify.project_version()}.crate"
    shutil.copy2(PARTS / "cargo" / "package" / crate.name, crate)
    for ok, details in (verify.check_sdist(sdist), verify.check_crate(crate)):
        if not ok:
            raise ValueError(details)
    record(SOURCE)


def builder(platform: str) -> str:
    return f"quay.io/pypa/{platform}@sha256:{IMAGES[platform]}"


def rust_directory(platform: str) -> Path:
    if not platform.startswith("musllinux"):
        return Path(output("rustc", "--print", "sysroot"))
    arch = platform.removeprefix("musllinux_1_2_")
    toolchain = f"{RUST}-{arch}-unknown-linux-musl"
    run("rustup", "toolchain", "install", toolchain, "--profile", "minimal", "--force-non-host", "--no-self-update")
    return Path(output("rustup", "show", "home")) / "toolchains" / toolchain


def build(platform: str) -> None:
    dest = PARTS / platform
    dest.mkdir(parents=True)
    if platform not in IMAGES:
        wheels(platform)
        return
    run(
        "docker",
        "run",
        "--rm",
        "-v",
        f"{ROOT}:/candidate-checkout:ro",
        "-v",
        f"{dest}:/candidate-checkout/build/candidate/{platform}",
        "-v",
        f"{rust_directory(platform)}:/candidate-rust:ro",
        "-w",
        "/candidate-checkout",
        builder(platform),
        "sh",
        "-ec",
        'export PATH="/candidate-rust/bin:$PATH"; git config --global --add safe.directory /candidate-checkout; '
        'exec /opt/python/cp311-cp311/bin/python scripts/release_candidate.py wheels "$1"',
        "sh",
        platform,
    )


def wheels(platform: str) -> None:
    from release_checks import check_wheel

    dest = PARTS / platform
    (sdist,) = SOURCE.glob("*.tar.gz")
    policy = "pypi"
    if platform in IMAGES:
        policy = "_".join(platform.split("_")[:3])
        installed = output("auditwheel", "--version")
        if "==".join(installed.split()[:2]) != AUDITWHEEL:
            raise ValueError(installed)
    elif platform.startswith("macosx"):
        os.environ["MACOSX_DEPLOYMENT_TARGET"] = "11.0"
    versions = {}
    with tempfile.TemporaryDirectory() as tmp:
        tree = verify.unpack_sdist(sdist, Path(tmp)).resolve()
        cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
        roots = [tree, cargo.resolve(), Path(output("rustc", "--print", "sysroot")), ROOT]
        os.environ["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(f"--remap-path-prefix={p}=." for p in roots)
        for family, version in PYTHONS.items():
            python, abi = verify.wheel_tags(family)
            if platform in IMAGES:
                tag = python + ("t" if version.endswith("t") else "")
                interpreter = f"/opt/python/{python}-{tag}/bin/python"
            else:
                run("uv", "python", "install", version)
                interpreter = output("uv", "python", "find", "--managed-python", version)
            versions[family] = output(interpreter, "-V")
            run(
                "uvx",
                "--from",
                MATURIN,
                "maturin",
                "build",
                "--release",
                "--locked",
                "--compatibility",
                policy,
                "--interpreter",
                interpreter,
                "--out",
                dest,
                cwd=tree,
            )
            wheel = dest / f"{verify.release_name()}-{python}-{abi}-{platform}.whl"
            check_wheel(wheel, family, platform, roots)
            if platform in IMAGES:
                report = output("auditwheel", "show", wheel)
                print(report)
                if f'following platform tag: "{platform}"' not in " ".join(report.split()):
                    raise ValueError(f"unexpected auditwheel policy for {wheel}")
    record(dest, python=versions, sdist=digest(sdist), image=builder(platform) if platform in IMAGES else None)


def check_source() -> None:
    run(
        "docker",
        "run",
        "--rm",
        "-v",
        f"{SOURCE}:/dist:ro",
        "-v",
        f"{rust_directory('source')}:/rust:ro",
        "-v",
        f"{ROOT / 'acceptance'}:/acceptance:ro",
        "-v",
        f"{ROOT / 'examples'}:/examples:ro",
        SLIM,
        "sh",
        "-ec",
        "apt-get update -qq; apt-get install -y --no-install-recommends gcc=4:12.2.0-3 libc6-dev=2.36-9+deb12u15; "
        'export PATH="/rust/bin:$PATH"; '
        f"python -m pip install --no-cache-dir {PIP}; python -m pip install --no-cache-dir /dist/*.tar.gz; "
        "python -I /acceptance/test_public.py; python -I /examples/quickstart.py",
    )


def smoke(platform: str) -> None:
    # uv can select an installed interpreter with +gil, but cannot download it by that name.
    run("uv", "python", "install", GIL_315)
    for version in (*PYTHONS.values(), GIL_315):
        family = verify.wheel_family(version)
        python, abi = verify.wheel_tags(family)
        wheel = PARTS / platform / f"{verify.release_name()}-{python}-{abi}-{platform}.whl"
        with tempfile.TemporaryDirectory() as tmp:
            venv = Path(tmp) / "venv"
            run("uv", "venv", "--managed-python", "--python", verify.uv_python_request(version), venv)
            py = verify.venv_python(venv)
            ok, message = verify.check_interpreter(py, version)
            if not ok:
                raise ValueError(message)
            run("uv", "pip", "install", "--python", py, PIP)
            run(py, "-I", "-m", "pip", "install", "--no-cache-dir", "--no-index", wheel, cwd=Path(tmp))
            for test in ("acceptance/test_public.py", "examples/quickstart.py"):
                run(py, "-I", ROOT / test, cwd=Path(tmp))


def check(platform: str) -> None:
    if platform not in IMAGES:
        smoke(platform)
        return
    # Bring just the static uv binary, not a compiler or any libraries from the build image.
    with tempfile.TemporaryDirectory() as tmp:
        container = output("docker", "create", UV, "/uv")
        try:
            run("docker", "cp", f"{container}:/uv", tmp)
        finally:
            run("docker", "rm", container)
        for image in [ALPINE] if platform.startswith("musllinux") else [ALMA, DEBIAN]:
            setup = "apk add --no-cache libgcc=14.2.0-r4 libstdc++=14.2.0-r4; " if image == ALPINE else ""
            run(
                "docker",
                "run",
                "--rm",
                "-v",
                f"{ROOT}:/src:ro",
                "-v",
                f"{tmp}/uv:/usr/local/bin/uv:ro",
                image,
                "sh",
                "-ec",
                setup + 'exec uv run --no-project --python 3.11.18 python /src/scripts/release_candidate.py smoke "$1"',
                "sh",
                platform,
            )


def collect() -> None:
    from release_checks import PYPI_FILE_LIMIT, check_wheel

    commit = output("git", "rev-parse", "HEAD")
    release = verify.release_name()
    sdist = SOURCE / f"{release}.tar.gz"
    crate = SOURCE / f"chronograph-core-{verify.project_version()}.crate"
    if sdist.stat().st_size > PYPI_FILE_LIMIT:
        raise ValueError(f"{sdist.name} exceeds the PyPI limit")
    files = [sdist, crate]
    stable = []
    builds = {}
    for target in ("source", *PLATFORMS):
        directory = PARTS / target
        data = json.loads((directory / "build.json").read_text(encoding="utf-8"))
        if data["commit"] != commit:
            raise ValueError(f"{target}: another commit")
        if target != "source":
            if data["sdist"] != digest(sdist):
                raise ValueError(f"{target}: another sdist")
            for family in PYTHONS:
                python, abi = verify.wheel_tags(family)
                wheel = directory / f"{release}-{python}-{abi}-{target}.whl"
                check_wheel(wheel, family, target, [])
                files.append(wheel)
                if abi.startswith("abi3"):
                    stable.append(wheel)
        if data["files"] != {p.name: digest(p) for p in files if p.parent == directory}:
            raise ValueError(f"{target}: files differ from build")
        builds[target] = data
    run("uvx", "--from", ABI_AUDIT, "abi3audit", "--strict", "--summary", *stable)
    run("uvx", "--from", TWINE, "twine", "check", "--strict", *(p for p in files if p != crate))
    dest = ROOT / "build" / "release-candidate"
    dest.mkdir()
    for path in files:
        shutil.copyfile(path, dest / path.name)
    manifest = {
        "commit": commit,
        "builds": builds,
        "checks": [PIP, ABI_AUDIT, TWINE, AUDITWHEEL],
        "install_images": [ALMA, DEBIAN, ALPINE, UV, SLIM],
        "install_python": [*PYTHONS.values(), GIL_315],
        "sizes": {p.name: p.stat().st_size for p in files},
    }
    (dest / "provenance.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    sums = "".join(f"{digest(p)}  {p.name}\n" for p in sorted(dest.iterdir()))
    (dest / "SHA256SUMS").write_text(sums, encoding="utf-8", newline="\n")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True, dest="command")
    commands.add_parser("source")
    commands.add_parser("check-source")
    commands.add_parser("collect")
    for name in ("build", "wheels", "check", "smoke"):
        commands.add_parser(name).add_argument("platform", choices=PLATFORMS)
    args = parser.parse_args()
    if args.command == "source":
        source()
    elif args.command == "check-source":
        check_source()
    elif args.command == "collect":
        collect()
    elif args.command == "build":
        build(args.platform)
    elif args.command == "check":
        check(args.platform)
    elif args.command == "smoke":
        smoke(args.platform)
    else:
        wheels(args.platform)


if __name__ == "__main__":
    main()
