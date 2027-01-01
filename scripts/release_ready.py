"""Whether the files of a release candidate can be published as the version of this checkout, and what goes where.

It publishes nothing. `.github/workflows/publish.yml` does that after the owner's approval (docs/release-checklist.md).
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import tomllib
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

import release_candidate as candidate
import verify

SOURCE = "https://github.com/yoichiozaki/chronograph"
# Pages that say whether there is a release, and what they say while there is none.
PAGES = (
    "README.md",
    "SECURITY.md",
    "python/README.md",
    "crates/chronograph-core/README.md",
    "docs/faq.md",
    "docs/release-checklist.md",
    "docs/stability.md",
    "scripts/build_site.py",
)
UNRELEASED = re.compile(r"\bunreleased\b|\bnothing is (published|released)\b|\bnot (yet )?published\b", re.IGNORECASE)


def python_files() -> list[str]:
    """The names of the source distribution and of all wheels of this version."""
    release = verify.release_name()
    wheels = [
        f"{release}-{'-'.join(verify.wheel_tags(family))}-{platform}.whl"
        for platform in candidate.PLATFORMS
        for family in candidate.PYTHONS
    ]
    return [f"{release}.tar.gz", *wheels]


def crate_file() -> str:
    return f"chronograph-core-{verify.project_version()}.crate"


def wrong_files(bundle: Path, commit: str) -> list[str]:
    """What keeps ``bundle`` from being what a candidate has checked for ``commit``."""
    expected = {*python_files(), crate_file(), "provenance.json"}
    lines = (bundle / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    checked = {name: digest for digest, name in (line.split("  ", 1) for line in lines)}
    there = {p.name: candidate.digest(p) for p in bundle.iterdir() if p.name != "SHA256SUMS"}
    wrong = [f"{name}: missing" for name in sorted(expected - there.keys())]
    wrong += [f"{name}: does not belong to this version" for name in sorted(there.keys() - expected)]
    wrong += [f"{name}: not the file that was checked" for name in sorted(there) if checked.get(name) != there[name]]
    if "provenance.json" in there:
        built = json.loads((bundle / "provenance.json").read_text(encoding="utf-8"))["commit"]
        if built != commit:
            wrong.append(f"built from {built}, but this is {commit}")
    return wrong


def section(root: Path) -> tuple[str, str]:
    """The heading of the newest section of the changelog, and its introduction."""
    text = (root / "CHANGELOG.md").read_text(encoding="utf-8")
    found = re.search(r"^## ([^\n]+)\n(.*?)(?=^##)", text, re.MULTILINE | re.DOTALL)
    if not found:
        raise ValueError("the changelog has no section")
    return found[1], found[2].strip()


def wrong_texts(root: Path) -> list[str]:
    """Where the checkout does not say yet that this version is released."""
    version = verify.project_version()
    heading, _ = section(root)
    wrong = []
    if not re.fullmatch(rf"{re.escape(version)} — \d{{4}}-\d{{2}}-\d{{2}}", heading):
        wrong.append(f"CHANGELOG.md: {heading!r} is not {version} with a date")
    for page in PAGES:
        for number, line in enumerate((root / page).read_text(encoding="utf-8").splitlines(), 1):
            if UNRELEASED.search(line):
                wrong.append(f"{page}:{number}: {line.strip()}")
    manifest = tomllib.loads((root / "crates" / "chronograph-core" / "Cargo.toml").read_text(encoding="utf-8"))
    if manifest["package"].get("publish") != ["crates-io"]:
        wrong.append('crates/chronograph-core/Cargo.toml: publish is not ["crates-io"]')
    return wrong


def notes(root: Path) -> str:
    """The introduction of the changelog as the text of a release on GitHub, where a relative link leads nowhere and
    every line break stays."""
    files = f"{SOURCE}/blob/v{verify.project_version()}/"
    text = re.sub(r"(?<=\S)\n(?=[^\s*|#-])", " ", section(root)[1])
    text = re.sub(r"\]\((?!https?://|#)", f"]({files}", text)
    return f"{text}\n\n[All changes]({files}CHANGELOG.md)\n"


def ask(url: str) -> dict[str, Any]:
    """What a registry tells about a version, or nothing if it does not have it."""
    request = urllib.request.Request(url, headers={"User-Agent": f"release check ({SOURCE})"})
    try:
        with urllib.request.urlopen(request, timeout=60) as answer:
            return json.load(answer)
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return {}
        raise


def state(files: dict[str, str], there: dict[str, str]) -> str:
    """Whether a registry has all ``files`` ("done") or lacks some, perhaps because an upload was interrupted ("open").
    Both name their SHA-256 sums."""
    other = sorted(name for name in files.keys() & there.keys() if files[name] != there[name])
    if other:
        raise SystemExit("\n".join(f"{name}: the registry has another file with this name" for name in other))
    return "done" if files.keys() <= there.keys() else "open"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path, help="the unpacked artifact `release-candidate`")
    bundle = parser.parse_args().bundle
    wrong = wrong_files(bundle, candidate.output("git", "rev-parse", "HEAD")) + wrong_texts(verify.ROOT)
    if wrong:
        raise SystemExit("\n".join(wrong))
    upload = verify.ROOT / "build" / "upload"
    for part, names in (("python", python_files()), ("rest", [crate_file(), "SHA256SUMS", "provenance.json"])):
        (upload / part).mkdir(parents=True)
        for name in names:
            shutil.copyfile(bundle / name, upload / part / name)
    (upload / "rest" / "notes.md").write_text(notes(verify.ROOT), encoding="utf-8", newline="\n")
    # Outputs of the step: the version, and which registries lack something of it.
    version = verify.project_version()
    print(f"version={version}")
    python = ask(f"https://pypi.org/pypi/chronograph-vg/{version}/json").get("urls", [])
    there = {file["filename"]: file["digests"]["sha256"] for file in python}
    print(f"pypi={state({name: candidate.digest(bundle / name) for name in python_files()}, there)}")
    crate = ask(f"https://crates.io/api/v1/crates/chronograph-core/{version}").get("version")
    there = {crate_file(): crate["checksum"]} if crate else {}
    print(f"crates={state({crate_file(): candidate.digest(bundle / crate_file())}, there)}")


if __name__ == "__main__":
    main()
