#!/usr/bin/env python3
"""Builds the static documentation site into ``build/site`` (used by the Pages workflow).

Requires the ``markdown`` package (pinned in requirements-dev.txt). Inputs: README.md, docs/*.md,
site/ (assets, the demo pages and the playground), target/doc (rustdoc, optional), the playground
engine (target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm, built with
``cargo build --profile wasm --target wasm32-unknown-unknown -p chronograph-wasm``),
build/site/demo/data.json (written by scripts/demo_data.py) and
build/site/demo/resilience/data.json (written by scripts/resilience_data.py), both with the
installed library, and the Ontology Studio's bundled data in site/demo/ontology/data, which must
equal the output of scripts/ontology_studio_data.py. Every required input is checked before
anything is written: the build never falls back to an engine left in the output directory by an
earlier build. The engine ships with LICENSE-MIT, LICENSE-APACHE and its own
THIRD-PARTY-NOTICES.txt (the Rust standard library code it links) in playground/, next to it and
its JavaScript wrapper; the Ontology Studio and Constellation load the same engine from there.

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

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ontology_studio_data
import third_party_notices as notices

ROOT = Path(__file__).resolve().parents[1]
ENGINE = ROOT / "target" / "wasm32-unknown-unknown" / "wasm" / "chronograph_wasm.wasm"
RUSTDOC = ROOT / "target" / "doc"
# Chronograph's license files, shipped next to the engine and its JavaScript wrapper.
LICENSES = ("LICENSE-MIT", "LICENSE-APACHE")
REPO = "https://github.com/yoichiozaki/chronograph"
SITE = "https://yoichiozaki.github.io/chronograph"
TAGLINE = "Chronograph: versioned graphs for what-if questions"
NAV = [
    ("Overview", "index.html"),
    ("Playground", "playground/index.html"),
    ("Demo", "demo/index.html"),
    ("Constellation", "demo/constellation/index.html"),
    ("Resilience Lab", "demo/resilience/index.html"),
    ("Ontology Studio", "demo/ontology/index.html"),
    ("Python API", "docs/python-api.html"),
    ("Library", "docs/library.html"),
    ("Linear programs", "docs/linear-programming.html"),
    ("Query", "docs/query.html"),
    ("Standing queries", "docs/standing-queries.html"),
    ("RDF", "docs/rdf.html"),
    ("SPARQL", "docs/sparql.html"),
    ("Datalog", "docs/datalog.html"),
    ("SHACL", "docs/shacl.html"),
    ("Ontologies", "docs/ontology.html"),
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
    "docs/linear-programming.md": "docs/linear-programming.html",
    "docs/query.md": "docs/query.html",
    "docs/standing-queries.md": "docs/standing-queries.html",
    "docs/rdf.md": "docs/rdf.html",
    "docs/sparql.md": "docs/sparql.html",
    "docs/datalog.md": "docs/datalog.html",
    "docs/shacl.md": "docs/shacl.html",
    "docs/ontology.md": "docs/ontology.html",
    "docs/wasm.md": "docs/wasm.html",
    "docs/gpu.md": "docs/gpu.html",
    "docs/recipes.md": "docs/recipes.html",
    "docs/semantics.md": "docs/semantics.html",
    "docs/algorithms.md": "docs/algorithms.html",
    "docs/format.md": "docs/format.html",
    "docs/extension.md": "docs/extension.html",
    "docs/performance.md": "docs/performance.html",
    "docs/research.md": "docs/research.html",
    "docs/constellation.md": "docs/constellation.html",
    "docs/resilience-lab.md": "docs/resilience-lab.html",
    "docs/ontology-studio.md": "docs/ontology-studio.html",
    "docs/verification.md": "docs/verification.html",
    "docs/stability.md": "docs/stability.html",
    "docs/faq.md": "docs/faq.html",
    "docs/decisions.md": "docs/decisions.html",
    "docs/release-checklist.md": "docs/release-checklist.html",
}

# Pictures in site/ are shown from the built site; links to other files there lead to their source.
PICTURES = {".jpg", ".png", ".svg"}

ENGINE_NOTICES = """\
Third-party notices for the Chronograph WebAssembly module
==========================================================

chronograph.wasm is the Chronograph engine (the crates chronograph-wasm and chronograph-core)
compiled for wasm32-unknown-unknown, and chronograph.js is its JavaScript wrapper. Both are part of
Chronograph, which is licensed under "MIT OR Apache-2.0" (LICENSE-MIT and LICENSE-APACHE, next to
this file). The engine has no dependencies of its own, but it statically links the Rust standard
library of its target and the code that library is built from, and chronograph-core compiles in
data of the Unicode Character Database: the components below. Keep this file and the two license
files with the module and the wrapper when you redistribute them.

This file is written by scripts/build_site.py with the site. The notices of the Python wheels, whose
extension module links other code, are in THIRD-PARTY-NOTICES.txt of the source repository.
"""
COMPILER_BUILTINS = """\
{rule}
compiler_builtins, with its math module from libm (part of the Rust standard library)
License: MIT AND Apache-2.0 WITH LLVM-exception; the math module (libm): MIT
Source: https://github.com/rust-lang/rust/tree/main/library/compiler-builtins
{rule}

compiler_builtins is derived from LLVM's compiler-rt (https://llvm.org/). Work derived from
compiler-rt prior to 2019-01-19 is usable under the MIT license, with the following copyright:

    Copyright (c) 2009-2016 by the contributors listed in CREDITS.TXT
    (https://github.com/llvm/llvm-project/blob/main/compiler-rt/CREDITS.TXT)

Work derived from compiler-rt after 2019-01-19 is usable under the Apache-2.0 license with the LLVM
exception, under which portions embedded into the object form of a program may be redistributed
without complying with Sections 4(a), 4(b) and 4(d) of the License.

The math module is the libm crate, usable under the MIT license:

    Copyright (c) 2018 Jorge Aparicio

Portions of libm are derived from musl libc (https://www.musl-libc.org/), Copyright © 2005-2020
Rich Felker, et al., and from the CORE-MATH project (https://core-math.gitlabpages.inria.fr/), whose
routines are available under the MIT license (for example Copyright (c) 2021-2022 Alexei
Sibidanov). Much of the math code is Copyright © 1993,2004 Sun Microsystems or Copyright ©
2003-2011 David Schultz or Copyright © 2003-2009 Steven G. Kargl or Copyright © 2003-2009 Bruce D.
Evans or Copyright © 2008 Stephen L. Moshier or Copyright © 2017-2018 Arm Limited, all licensed
under extremely permissive terms. The Sun Microsystems code carries notices of this form:

    Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.
    Developed at SunPro, a Sun Microsystems, Inc. business.
    Permission to use, copy, modify, and distribute this
    software is freely granted, provided that this notice
    is preserved.

    Copyright (C) 2004 by Sun Microsystems, Inc. All rights reserved.
    Permission to use, copy, modify, and distribute this
    software is freely granted, provided that this notice
    is preserved.

The MIT license of compiler_builtins and libm:

{mit}
"""
# The crates.io crates that the standard library links into the engine on wasm32-unknown-unknown
# (its allocator and its hash map), both offered under MIT OR Apache-2.0: source and copyright line.
STD_CRATES = {
    "dlmalloc": ("https://github.com/alexcrichton/dlmalloc-rs", "Copyright (c) 2014 Alex Crichton"),
    "hashbrown": ("https://github.com/rust-lang/hashbrown", "Copyright (c) 2016 Amanieu d'Antras"),
}
# Source paths of crates.io crates, as the standard library's panic locations name them.
CRATE_PATH = re.compile(rb"/(?:cargo/registry/[0-9a-f]+|rust/deps)/([A-Za-z0-9_-]+?)-(\d+\.\d+\.\d+[0-9A-Za-z.+-]*)/")


def unreviewed_crates(engine: bytes) -> list[str]:
    """crates.io crates named by source paths in the engine whose notices are not in STD_CRATES."""
    found = {(m.group(1).decode(), m.group(2).decode()) for m in CRATE_PATH.finditer(engine)}
    return sorted(f"{name} {version}" for name, version in found if name not in STD_CRATES)


def engine_notices() -> str:
    """THIRD-PARTY-NOTICES.txt of the engine: the standard library section of the wheels' notices
    (scripts/third_party_notices.py), then the code that library is built from on the engine's target."""
    mit = notices.mit_permission()
    parts = [
        ENGINE_NOTICES,
        notices.section(
            "Rust standard library (core, alloc, std, panic_abort)",
            "MIT OR Apache-2.0",
            "https://github.com/rust-lang/rust",
            "Copyright (c) The Rust Project Developers\n\n" + mit,
        ),
        COMPILER_BUILTINS.format(rule=notices.RULE, mit=mit),
    ]
    for name, (source, copyright_line) in sorted(STD_CRATES.items()):
        title = f"{name} (a dependency of the Rust standard library)"
        parts.append(notices.section(title, "MIT OR Apache-2.0", source, f"{copyright_line}\n\n{mit}"))
    parts.append(notices.unicode_section())
    return "\n".join(parts)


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
    if rel.startswith("site/") and resolved.suffix in PICTURES:
        return "../" * len(Path(PAGES[source]).parent.parts) + rel.removeprefix("site/")
    kind = "tree" if resolved.is_dir() else "blob"
    return f"{REPO}/{kind}/main/{rel}" + (f"#{anchor}" if anchor else "")


def icons(up: str) -> str:
    """The icon as every page names it; scripts/icons.mjs makes the pictures from the SVG file."""
    return f"""<link rel="icon" href="{up}assets/icon.svg" type="image/svg+xml" sizes="any">
<link rel="icon" href="{up}assets/icon-48.png" type="image/png" sizes="48x48">
<link rel="apple-touch-icon" href="{up}assets/icon-180.png">"""


def render(source: str, out_root: Path) -> None:
    text = (ROOT / source).read_text(encoding="utf-8")
    text = re.sub(r"\]\(([^)\s]+)\)", lambda m: f"]({rewrite_link(m.group(1), source)})", text)
    text = re.sub(r'(<img src=")([^"]+)', lambda m: m.group(1) + rewrite_link(m.group(2), source), text)
    body = markdown.markdown(text, extensions=["fenced_code", "tables", "toc", "sane_lists"])
    out = out_root / PAGES[source]
    depth = len(Path(PAGES[source]).parent.parts)
    up = "../" * depth
    nav = "".join(
        f'<a href="{href if href.startswith("http") else up + href}">{html.escape(name)}</a>' for name, href in NAV
    )
    heading = re.search(r"^#\s+(.+)$", text, re.M)
    title = f"{heading.group(1)} — Chronograph" if heading and source != "README.md" else TAGLINE
    brand = f'<img src="{up}assets/icon.svg" alt="" width="24" height="24">'
    version = project_version()
    source_link = f'<a href="{REPO}/blob/main/{source}">{source}</a>'
    page = f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title)}</title>
<meta property="og:title" content="{html.escape(title)}">
<meta property="og:image" content="{SITE}/assets/card.jpg">
<meta name="twitter:card" content="summary_large_image">
{icons(up)}
<link rel="stylesheet" href="{up}assets/style.css"></head>
<body><header class="top"><a class="brand" href="{up}index.html">{brand}Chronograph</a><nav>{nav}</nav></header>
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
    stale = ontology_studio_data.check(ontology_studio_data.generate(), ontology_studio_data.OUT)
    if stale:
        print(
            "error: the Ontology Studio's data is not the generator's output ("
            + "; ".join(stale)
            + "); run `python scripts/ontology_studio_data.py`",
            file=sys.stderr,
        )
        return 1
    engine = ENGINE.read_bytes()
    unreviewed = unreviewed_crates(engine)
    if unreviewed:
        print(
            f"error: the playground engine links {', '.join(unreviewed)}; review the license and add the "
            "notice to STD_CRATES in scripts/build_site.py",
            file=sys.stderr,
        )
        return 1
    out.mkdir(parents=True, exist_ok=True)
    for sub in ("assets", "demo", "playground"):
        shutil.copytree(ROOT / "site" / sub, out / sub, dirs_exist_ok=True)
    for source in PAGES:
        render(source, out)
    if RUSTDOC.exists():
        shutil.copytree(RUSTDOC, out / "rustdoc", dirs_exist_ok=True)
    else:
        print("warning: target/doc missing; run `cargo doc --no-deps -p chronograph-core` first", file=sys.stderr)
    playground = out / "playground"
    (playground / "chronograph.wasm").write_bytes(engine)
    for name in LICENSES:
        shutil.copyfile(ROOT / name, playground / name)
    (playground / "THIRD-PARTY-NOTICES.txt").write_text(engine_notices(), encoding="utf-8", newline="\n")
    (out / ".nojekyll").write_text("", encoding="utf-8")
    print(f"site written to {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
