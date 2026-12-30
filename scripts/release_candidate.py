"""Build and check release candidates, never publish. See docs/release-checklist.md."""

from __future__ import annotations

import argparse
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


def run(*args: str | Path, cwd: Path = ROOT) -> None:
    subprocess.run(args, cwd=cwd, check=True)


def output(*args: str | Path) -> str:
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def record(directory: Path, **details: object) -> None:
    tools = {"rustc": output("rustc", "-V"), "cargo": output("cargo", "-V"), "uv": output("uv", "-V")}
    if tools["rustc"].split()[1] != RUST or tools["uv"].split()[1] != "0.14.0":
        raise ValueError(tools)
    data = {"commit": output("git", "rev-parse", "HEAD"), **tools, "backend": MATURIN, **details}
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
    elif platform.startswith("macosx"):
        os.environ["MACOSX_DEPLOYMENT_TARGET"] = "11.0"
    versions = {}
    with tempfile.TemporaryDirectory() as tmp:
        tree = verify.unpack_sdist(sdist, Path(tmp))
        cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
        roots = [tree, cargo, Path(output("rustc", "--print", "sysroot")), ROOT]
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
                if platform not in report.split("following platform tag:")[-1].split("The wheel")[0]:
                    raise ValueError(f"unexpected auditwheel policy for {wheel}")
    record(dest, python=versions, image=builder(platform) if platform in IMAGES else None)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True, dest="command")
    commands.add_parser("source")
    for name in ("build", "wheels"):
        commands.add_parser(name).add_argument("platform", choices=PLATFORMS)
    args = parser.parse_args()
    if args.command == "source":
        source()
    elif args.command == "build":
        build(args.platform)
    else:
        wheels(args.platform)


if __name__ == "__main__":
    main()
