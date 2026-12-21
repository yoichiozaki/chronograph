#!/usr/bin/env python3
"""Builds the static documentation site into ``build/site`` (used by the Pages workflow).

Requires the ``markdown`` package (pinned in requirements-dev.txt). Inputs: README.md, docs/*.md,
site/ (assets, the demo pages and the playground), target/doc (rustdoc, optional), the playground
engine (target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm, built with
``cargo build --profile wasm --target wasm32-unknown-unknown -p chronograph-wasm``),
build/site/demo/data.json (written by scripts/demo_data.py) and
build/site/demo/resilience/data.json (written by scripts/resilience_data.py), both with the
installed library. Every required input is checked before anything is written: the build never
falls back to an engine left in the output directory by an earlier build.

    python scripts/build_site.py [--out build/site]
"""

from __future__ import annotations

import argparse
import html
import re
import shutil
import sys
from pathlib import Path

import markdown

ROOT = Path(__file__).resolve().parents[1]
ENGINE = ROOT / "target" / "wasm32-unknown-unknown" / "wasm" / "chronograph_wasm.wasm"
RUSTDOC = ROOT / "target" / "doc"
REPO = "https://github.com/yoichiozaki/chronograph"
NAV = [
    ("Overview", "index.html"),
    ("Playground", "playground/index.html"),
    ("Demo", "demo/index.html"),
    ("Resilience Lab", "demo/resilience/index.html"),
    ("Python API", "docs/python-api.html"),
    ("Library", "docs/library.html"),
    ("Query", "docs/query.html"),
    ("WebAssembly", "docs/wasm.html"),
    ("GPU", "docs/gpu.html"),
    ("Recipes", "docs/recipes.html"),
    ("Semantics", "docs/semantics.html"),
    ("Algorithms", "docs/algorithms.html"),
    ("Format", "docs/format.html"),
    ("Extension API", "docs/extension.html"),
    ("Performance", "docs/performance.html"),
    ("Research", "docs/research.html"),
    ("Verification", "docs/verification.html"),
    ("Stability", "docs/stability.html"),
    ("FAQ", "docs/faq.html"),
    ("Rust API", "rustdoc/chronograph_core/index.html"),
    ("GitHub", REPO),
]
PAGES = {
    "README.md": "index.html",
    "CHANGELOG.md": "changelog.html",
    "docs/python-api.md": "docs/python-api.html",
    "docs/library.md": "docs/library.html",
    "docs/query.md": "docs/query.html",
    "docs/wasm.md": "docs/wasm.html",
    "docs/gpu.md": "docs/gpu.html",
    "docs/recipes.md": "docs/recipes.html",
    "docs/semantics.md": "docs/semantics.html",
    "docs/algorithms.md": "docs/algorithms.html",
    "docs/format.md": "docs/format.html",
    "docs/extension.md": "docs/extension.html",
    "docs/performance.md": "docs/performance.html",
    "docs/research.md": "docs/research.html",
    "docs/resilience-lab.md": "docs/resilience-lab.html",
    "docs/verification.md": "docs/verification.html",
    "docs/stability.md": "docs/stability.html",
    "docs/faq.md": "docs/faq.html",
    "docs/decisions.md": "docs/decisions.html",
    "docs/release-checklist.md": "docs/release-checklist.html",
}


def project_version() -> str:
    import tomllib

    return str(tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]["version"])


def rewrite_link(target: str, source: str) -> str:
    if re.match(r"^[a-z]+:", target) or target.startswith("#"):
        return target
    path, _, anchor = target.partition("#")
    resolved = (ROOT / Path(source).parent / path).resolve()
    try:
        rel = resolved.relative_to(ROOT).as_posix()
    except ValueError:
        return target
    if rel in PAGES:
        out_from = Path(PAGES[source]).parent
        dest = Path(PAGES[rel])
        link = Path(*([".."] * len(out_from.parts)), dest).as_posix() if out_from.parts else dest.as_posix()
        return link + (f"#{anchor}" if anchor else "")
    kind = "tree" if resolved.is_dir() else "blob"
    return f"{REPO}/{kind}/main/{rel}" + (f"#{anchor}" if anchor else "")


def render(source: str, out_root: Path) -> None:
    text = (ROOT / source).read_text(encoding="utf-8")
    text = re.sub(r"\]\(([^)\s]+)\)", lambda m: f"]({rewrite_link(m.group(1), source)})", text)
    body = markdown.markdown(text, extensions=["fenced_code", "tables", "toc", "sane_lists"])
    out = out_root / PAGES[source]
    depth = len(Path(PAGES[source]).parent.parts)
    up = "../" * depth
    nav = "".join(
        f'<a href="{href if href.startswith("http") else up + href}">{html.escape(name)}</a>' for name, href in NAV
    )
    title = re.search(r"^#\s+(.+)$", text, re.M)
    version = project_version()
    source_link = f'<a href="{REPO}/blob/main/{source}">{source}</a>'
    page = f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title.group(1) if title else "Chronograph")} — Chronograph</title>
<link rel="stylesheet" href="{up}assets/style.css"></head>
<body><header class="top"><a class="brand" href="{up}index.html">Chronograph</a><nav>{nav}</nav></header>
<main class="doc">{body}</main>
<footer class="foot">Chronograph {version} (unreleased) · MIT OR Apache-2.0. Source: {source_link}.</footer>
</body></html>"""
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(page, encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", type=Path, default=ROOT / "build" / "site")
    args = ap.parse_args(argv)
    out: Path = args.out
    # Every input is checked before anything is written, so that an output directory left by an
    # earlier build (with its engine and data) cannot stand in for a missing input.
    if not ENGINE.is_file():
        print(
            f"error: the playground engine {ENGINE} is missing; run `cargo build --locked --profile wasm "
            "--target wasm32-unknown-unknown -p chronograph-wasm` first",
            file=sys.stderr,
        )
        return 1
    if not (out / "demo" / "data.json").exists():
        print("error: demo data missing; run `python scripts/demo_data.py` first", file=sys.stderr)
        return 1
    if not (out / "demo" / "resilience" / "data.json").exists():
        print("error: Resilience Lab data missing; run `python scripts/resilience_data.py` first", file=sys.stderr)
        return 1
    engine = ENGINE.read_bytes()
    out.mkdir(parents=True, exist_ok=True)
    for sub in ("assets", "demo", "playground"):
        shutil.copytree(ROOT / "site" / sub, out / sub, dirs_exist_ok=True)
    for source in PAGES:
        render(source, out)
    if RUSTDOC.exists():
        shutil.copytree(RUSTDOC, out / "rustdoc", dirs_exist_ok=True)
    else:
        print("warning: target/doc missing; run `cargo doc --no-deps -p chronograph-core` first", file=sys.stderr)
    (out / "playground" / "chronograph.wasm").write_bytes(engine)
    (out / ".nojekyll").write_text("", encoding="utf-8")
    print(f"site written to {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
