#!/usr/bin/env python3
"""Builds the static documentation site into ``build/site`` (used by the Pages workflow).

Requires the ``markdown`` package (pinned in requirements-dev.txt). Inputs: README.md, CHANGELOG.md,
SECURITY.md, CONTRIBUTING.md, docs/*.md, the Python sources (scripts/api_reference.py makes the
reference of the Python API from them), site/ (assets, the demo pages and the playground),
target/doc (rustdoc, optional), the playground engine
(target/wasm32-unknown-unknown/wasm/chronograph_wasm.wasm, built with
``cargo build --profile wasm --target wasm32-unknown-unknown -p chronograph-wasm``),
build/site/demo/data.json (written by scripts/demo_data.py) and
build/site/demo/resilience/data.json (written by scripts/resilience_data.py), both with the
installed library, and the Ontology Studio's bundled data in site/demo/ontology/data, which must
equal the output of scripts/ontology_studio_data.py. Every required input is checked before
anything is written: the build never falls back to an engine left in the output directory by an
earlier build. The engine ships with LICENSE-MIT, LICENSE-APACHE and its own
THIRD-PARTY-NOTICES.txt (the Rust standard library code it links) in playground/, next to it and
its JavaScript wrapper; the Ontology Studio and Constellation load the same engine from there.

Every page gets the same header, the documentation also the list of all pages (GROUPS) and of its own
sections. The search (site/assets/site.js) works without a server, from assets/search.json.

    python scripts/build_site.py [--out build/site]
"""

from __future__ import annotations

import argparse
import html
import json
import re
import shutil
import sys
from pathlib import Path
from typing import Any, NamedTuple

import markdown

sys.path.insert(0, str(Path(__file__).resolve().parent))
import api_reference
import decisions
import ontology_studio_data
import third_party_notices as notices

ROOT = Path(__file__).resolve().parents[1]
ENGINE = ROOT / "target" / "wasm32-unknown-unknown" / "wasm" / "chronograph_wasm.wasm"
RUSTDOC = ROOT / "target" / "doc"
# Chronograph's license files, shipped next to the engine and its JavaScript wrapper.
LICENSES = ("LICENSE-MIT", "LICENSE-APACHE")
REPO = "https://github.com/yoichiozaki/chronograph"
SITE = "https://yoichiozaki.github.io/chronograph"
URI_SCHEME = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")
TAGLINE = "Chronograph: versioned graphs for what-if questions"
RUST_API = "rustdoc/chronograph_core/index.html"
# The documentation by topic, as the sidebar of every page lists it: Markdown sources, modules of the
# Python API reference (scripts/api_reference.py) and other pages, each with the name it goes by.
GROUPS = [
    (
        "Start",
        [
            ("README.md", "Overview"),
            ("docs/alternatives.md", "Other tools"),
            ("docs/recipes.md", "Recipes"),
            ("docs/faq.md", "FAQ"),
        ],
    ),
    (
        "Python",
        [("docs/python-api.md", "Guide"), *((f"module:{m}", m) for m in api_reference.MODULES)],
    ),
    (
        "Graphs and algorithms",
        [
            ("docs/library.md", "Algorithm library"),
            ("docs/networkx.md", "NetworkX backend"),
            ("docs/algorithms.md", "Incremental indexes"),
            ("docs/linear-programming.md", "Linear programs"),
            ("docs/gpu.md", "GPU"),
        ],
    ),
    (
        "Queries",
        [
            ("docs/query.md", "Cypher"),
            ("docs/standing-queries.md", "Standing queries"),
            ("docs/slow-queries.md", "Slow queries"),
            ("docs/datalog.md", "Datalog"),
        ],
    ),
    (
        "Knowledge graphs",
        [
            ("docs/rdf.md", "RDF"),
            ("docs/sparql.md", "SPARQL"),
            ("docs/shacl.md", "SHACL"),
            ("docs/ontology.md", "Ontologies"),
            ("docs/git.md", "Graphs in Git"),
        ],
    ),
    (
        "Demos explained",
        [
            ("docs/constellation.md", "Constellation"),
            ("docs/resilience-lab.md", "Resilience Lab"),
            ("docs/ontology-studio.md", "Ontology Studio"),
        ],
    ),
    (
        "Rust and JavaScript",
        [(RUST_API, "Rust API"), ("docs/extension.md", "Extension API"), ("docs/wasm.md", "WebAssembly")],
    ),
    (
        "Specification",
        [("docs/semantics.md", "Semantics"), ("docs/format.md", "File formats"), ("docs/stability.md", "Stability")],
    ),
    (
        "Evidence",
        [
            ("docs/performance.md", "Performance"),
            ("docs/verification.md", "Verification"),
            ("docs/research.md", "Research"),
            ("docs/decisions.md", "Decisions"),
        ],
    ),
    (
        "Project",
        [
            ("CHANGELOG.md", "Changelog"),
            ("SECURITY.md", "Security"),
            ("CONTRIBUTING.md", "Contributing"),
            ("docs/release-checklist.md", "Release checklist"),
        ],
    ),
]
DEMOS = [
    ("demo/index.html", "Interactive demo"),
    ("demo/beside/index.html", "Side by side"),
    ("demo/constellation/index.html", "Constellation"),
    ("demo/resilience/index.html", "Resilience Lab"),
    ("demo/ontology/index.html", "Ontology Studio"),
]
PAGES = {
    "README.md": "index.html",
    "CHANGELOG.md": "changelog.html",
    "SECURITY.md": "security.html",
    "CONTRIBUTING.md": "contributing.html",
    "docs/alternatives.md": "docs/alternatives.html",
    "docs/python-api.md": "docs/python-api.html",
    "docs/library.md": "docs/library.html",
    "docs/networkx.md": "docs/networkx.html",
    "docs/linear-programming.md": "docs/linear-programming.html",
    "docs/query.md": "docs/query.html",
    "docs/standing-queries.md": "docs/standing-queries.html",
    "docs/slow-queries.md": "docs/slow-queries.html",
    "docs/rdf.md": "docs/rdf.html",
    "docs/sparql.md": "docs/sparql.html",
    "docs/datalog.md": "docs/datalog.html",
    "docs/shacl.md": "docs/shacl.html",
    "docs/ontology.md": "docs/ontology.html",
    "docs/git.md": "docs/git.html",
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
    parts += [notices.unicode_section(), notices.networkx_section()]
    return "\n".join(parts)


def project_version() -> str:
    import tomllib

    return str(tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]["version"])


def rewrite_link(target: str, source: str) -> str:
    if target == SITE or target.startswith(f"{SITE}/"):
        # The source names a page that only the site has: as a relative link it also works offline.
        path, _, anchor = target.removeprefix(SITE).removeprefix("/").partition("#")
        up = "../" * len(Path(PAGES[source]).parent.parts)
        if not path or path.endswith("/"):
            path += "index.html"
        return up + path + (f"#{anchor}" if anchor else "")
    if URI_SCHEME.match(target) or target.startswith("#"):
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


def target_of(item: str) -> str:
    """The page of an entry of GROUPS."""
    if item.startswith("module:"):
        return api_reference.page_of(item.removeprefix("module:"))
    return PAGES.get(item, item)


def header(up: str, current: str, skip: str = "main", how: str = "") -> str:
    """The top of every page, demos included: one line, or two on a phone."""
    demos = "".join(link(up, target, name, current) for target, name in DEMOS)
    links = [
        f'<a href="{up}index.html">Docs</a>',
        link(up, "playground/index.html", "Playground", current),
        f'<details class="menu"><summary>Demos</summary><div>{demos}</div></details>',
        link(up, how, "How it works", current) if how else link(up, "docs/python-api.html", "Python", current),
        f'<a href="{REPO}">GitHub</a>',
    ]
    field = "Search the documentation"
    return f"""<a class="skip" href="#{skip}">Skip to the content</a>
<header class="top">
  <a class="brand" href="{up}index.html"><img src="{up}assets/icon.svg" alt="" width="24" height="24">Chronograph</a>
  <nav aria-label="Site">{"".join(links)}</nav>
  <form class="search" role="search" data-root="{up}">
    <input id="search" type="search" placeholder="{field}" aria-label="{field}" autocomplete="off" spellcheck="false">
  </form>
</header>"""


HEADER = re.compile(r"<!-- header((?: \w+=\S+)*) -->")


def static_page(file: Path, out_root: Path) -> None:
    """Puts the common header into a handwritten page (its place is ``<!-- header skip=... how=... -->``)."""
    text = file.read_text(encoding="utf-8")
    current = file.relative_to(out_root).as_posix()
    up = "../" * (len(file.relative_to(out_root).parts) - 1)
    found = HEADER.search(text)
    if found is None:
        raise ValueError(f"{current} has no place for the header")
    options = dict(pair.split("=", 1) for pair in found[1].split())
    text = text.replace(found[0], header(up, current, options.get("skip", "main"), options.get("how", "")))
    file.write_text(text.replace("</head>", f"{script(up)}\n</head>", 1), encoding="utf-8", newline="\n")


def script(up: str) -> str:
    return f'<script type="module" src="{up}assets/site.js"></script>'


def link(up: str, target: str, name: str, current: str) -> str:
    here = ' aria-current="page"' if target == current else ""
    return f'<a href="{up}{target}"{here}>{html.escape(name)}</a>'


def sidebar(up: str, current: str) -> str:
    out = []
    for title, items in GROUPS:
        links = "".join(f"<li>{link(up, target_of(item), name, current)}</li>" for item, name in items)
        out.append(f"<h2>{html.escape(title)}</h2><ul>{links}</ul>")
    return "".join(out)


def contents(tokens: list[dict[str, Any]]) -> str:
    """ "On this page": the sections, and their subsections unless there are very many."""
    sections = [s for t in tokens for s in (t["children"] if t["level"] == 1 else [t])]
    deep = sum(1 + len(s["children"]) for s in sections) <= 40

    def item(s: dict[str, Any], children: bool) -> str:
        below = "".join(item(c, False) for c in s["children"]) if children else ""
        return f'<li><a href="#{s["id"]}">{s["name"]}</a>{f"<ul>{below}</ul>" if below else ""}</li>'

    return "".join(item(s, deep) for s in sections)


# The foldable lists are open in the HTML, for wide screens and without scripts; on a narrow screen
# they are closed before the browser shows the page.
FOLD = (
    "<script>if(matchMedia('(max-width:899px)').matches)"
    "document.currentScript.previousElementSibling.open=false</script>"
)
FOLD_TOC = FOLD.replace("899", "1279")


def folding(kind: str, title: str, label: str, content: str, script: str) -> str:
    nav = f'<nav aria-label="{label}">{content}</nav>'
    return f'<details class="{kind}" open><summary>{title}</summary>{nav}</details>{script}'


def page_html(current: str, title: str, body: str, toc: str, footer: str) -> str:
    up = "../" * (len(Path(current).parts) - 1)
    pages = folding("side", "All pages", "Documentation", sidebar(up, current), FOLD)
    on_page = folding("toc", "On this page", "On this page", f"<ul>{toc}</ul>", FOLD_TOC) if toc else ""
    return f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title)}</title>
<meta property="og:title" content="{html.escape(title)}">
<meta property="og:image" content="{SITE}/assets/card.jpg">
<meta name="twitter:card" content="summary_large_image">
{icons(up)}
<link rel="stylesheet" href="{up}assets/style.css">
{script(up)}</head>
<body>{header(up, current)}
<div class="shell">
{pages}
{on_page}
<main class="doc" id="main">{body}</main>
</div>
<footer class="foot">Chronograph {project_version()} (unreleased) · MIT OR Apache-2.0. {footer}</footer>
</body></html>"""


CODE = re.compile(r"(<pre>.*?</pre>|<a\b.*?</a>|<h[1-6]\b.*?</h[1-6]>)|<code>([\w.]+)(\(\))?</code>", re.DOTALL)
# Pages whose text is about certain modules: there, a bare name in code font means theirs, the first one's
# if several have it.
SUBJECTS = {
    "docs/library.md": ("algorithms", "generators", "chronograph"),
    "docs/linear-programming.md": ("algorithms",),
    "docs/wasm.md": ("algorithms", "generators"),
    "docs/rdf.md": ("rdf",),
    "docs/sparql.md": ("sparql",),
    "docs/shacl.md": ("shacl",),
    "docs/ontology.md": ("ontology",),
    "docs/python-api.md": ("chronograph", "typing"),
}


def link_names(body: str, source: str, modules: list[api_reference.Module]) -> str:
    """Links names in code font to the API reference: dotted ones (``rdf.parse``, ``alg.bfs_tree``)
    everywhere, bare ones on the pages about their module. Code blocks and headings stay as they are."""
    up = "../" * len(Path(PAGES[source]).parent.parts)
    targets: dict[str, str] = {}
    subjects = SUBJECTS.get(source, ())
    for module in sorted(modules, key=lambda m: subjects.index(m.name) if m.name in subjects else len(subjects)):
        short = {"algorithms": "alg", "generators": "gen", "chronograph": "cg"}.get(module.name, module.name)
        for e in module.entries:
            url = f"{up}{api_reference.page_of(module.name)}#{api_reference.anchor(module.name, e.name)}"
            for prefix in {f"{module.name}.", f"{short}.", f"chronograph.{module.name}."}:
                targets[prefix + e.name] = url
            if module.name in subjects and len(e.name) > 1:
                targets.setdefault(e.name, url)

    def replace(m: re.Match[str]) -> str:
        if m[1] or m[2] not in targets:
            return m[0]
        return f'<a class="api-link" href="{targets[m[2]]}">{m[0]}</a>'

    return CODE.sub(replace, body)


LOG_LINK = r'<a href="[^"#]*decisions\.html">([^<]*\d[^<]*)</a>'
# What a reference in the text of a page is not: code, headings, other links and tags.
APART = r"<pre>.*?</pre>|<code>.*?</code>|<h[1-6]\b.*?</h[1-6]>|<a\b.*?</a>|<[^>]*>"
DECISION = re.compile(rf"{LOG_LINK}|{APART}|({decisions.REFERENCE.pattern})", re.DOTALL)


def link_decisions(body: str, source: str) -> str:
    """Links the decisions that a page refers to, whether it links their page or not, to their entries."""
    known = {number for number, _ in decisions.entries((ROOT / decisions.LOG).read_text(encoding="utf-8"))}
    address = "" if source == decisions.LOG else rewrite_link(f"{SITE}/{PAGES[decisions.LOG]}", source)

    def replace(m: re.Match[str]) -> str:
        reference = m[1] or m[2]
        found = decisions.linked(reference, address, known) if reference else m[0]
        return m[0] if found == reference else found

    return DECISION.sub(replace, body)


def render(source: str, out_root: Path, modules: list[api_reference.Module]) -> list[Section]:
    """Writes the page of a Markdown file and returns its sections for the search."""
    text = (ROOT / source).read_text(encoding="utf-8")
    if source == decisions.LOG:
        # A list would count its items itself. The mark becomes the number and the address of the entry. Without the
        # empty line, this converter takes an entry for a part of the one before if that ends with a paragraph.
        text = decisions.ENTRY.sub(r'\n\g<0><a id="decision-\1"></a>', text)
    text = re.sub(r"\]\(([^)\s]+)\)", lambda m: f"]({rewrite_link(m.group(1), source)})", text)
    text = re.sub(r'(<img src=")([^"]+)', lambda m: m.group(1) + rewrite_link(m.group(2), source), text)
    md = markdown.Markdown(extensions=["fenced_code", "tables", "toc", "sane_lists"])
    # A cell of a table needs `\\|` for a bar, which this converter leaves as it is in code.
    body = re.sub(r"<td\b.*?</td>", lambda m: m[0].replace("\\|", "|"), md.convert(text), flags=re.DOTALL)
    body = re.sub(r'<li>(\s*(?:<p>)?)<a id="(decision-(\d+))"></a>', r'<li id="\2" value="\3">\1', body)
    current = PAGES[source]
    heading = re.search(r"^#\s+(.+)$", text, re.M)
    name = heading.group(1) if heading else source
    title = TAGLINE if source == "README.md" else f"{name} — Chronograph"
    footer = f'Source: <a href="{REPO}/blob/main/{source}">{source}</a>.'
    toc = contents(md.toc_tokens)  # type: ignore[attr-defined]
    linked = link_names(link_decisions(body, source), source, modules)
    write(out_root / current, page_html(current, title, linked, toc, footer))
    return sections(current, "Chronograph" if source == "README.md" else name, body)


def write(file: Path, text: str) -> None:
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text, encoding="utf-8", newline="\n")


# --- the Python API reference -----------------------------------------------------------------------


def library_tables() -> tuple[dict[str, str], dict[str, str]]:
    """What docs/library.md says about each function: its method and cost as HTML, and its section."""
    notes: dict[str, str] = {}
    section_of: dict[str, str] = {}
    section = ""
    header_seen = False
    for line in (ROOT / "docs" / "library.md").read_text(encoding="utf-8").splitlines():
        if line.startswith("## "):
            section, header_seen = line[3:].strip(), False
        elif line.startswith("| Function |"):
            header_seen = True
        elif header_seen and line.startswith("| `"):
            cells = [c.strip().replace("\\|", "|") for c in re.split(r"(?<!\\)\|", line)[1:-1]]
            shown = [markdown.markdown(c).removeprefix("<p>").removesuffix("</p>") for c in cells]
            shown = [re.sub(r'href="([^"]+)"', lambda m: f'href="{reference_link(m[1])}"', c) for c in shown]
            for name in re.findall(r"`(\w+)`", cells[0]):
                notes[name] = (
                    f'<dl class="api-notes"><dt>Method</dt><dd>{shown[1]}</dd><dt>Cost</dt><dd>{shown[2]}</dd></dl>'
                )
                section_of[name] = section
    return notes, section_of


def reference_link(target: str) -> str:
    """A link of docs/library.md on a page of the reference, which is one directory below."""
    if target.startswith("#"):
        return "../library.html" + target
    link = rewrite_link(target, "docs/library.md")
    return link if URI_SCHEME.match(link) else "../" + link


def render_reference(
    module: api_reference.Module, modules: list[api_reference.Module], out_root: Path
) -> list[Section]:
    current = api_reference.page_of(module.name)
    notes, section_of = library_tables() if module.name == "algorithms" else ({}, {})
    body, toc = api_reference.render(module, modules, notes, section_of)
    full = "chronograph" if module.name == "chronograph" else f"chronograph.{module.name}"
    footer = "Signatures and descriptions of the installed package, generated with this site."
    write(out_root / current, page_html(current, f"{full} — Python API — Chronograph", body, contents(toc), footer))
    found = [Section(current, f"{full} (Python API)", "", api_reference.first_sentence(module.doc))]
    for e in module.entries:
        text = f"{one_line(e.signatures[0])} {api_reference.plain(e.doc)}"
        found.append(Section(f"{current}#{api_reference.anchor(module.name, e.name)}", full, e.name, text))
        for m in e.members:
            text = f"{one_line(m.signatures[0])} {api_reference.plain(m.doc)}"
            url = f"{current}#{api_reference.anchor(module.name, e.name)}.{m.name}"
            found.append(Section(url, full, f"{e.name}.{m.name}", text))
    return found


def one_line(signature: str) -> str:
    return re.sub(r",\s*\n\)", ")", signature).replace("(\n    ", "(").replace("\n    ", " ")


# --- the search ---------------------------------------------------------------------------------------


class Section(NamedTuple):
    """One entry of the search index (assets/search.json): where it is, its page, its heading, its text."""

    url: str
    page: str
    heading: str
    text: str


def sections(current: str, page: str, body: str) -> list[Section]:
    """A page in pieces, one for each heading with an address. The title of a decision is one as well."""
    out = []
    title = r'<li id="(decision-\d+)" value="(\d+)">\s*(?:<p>)?<strong>(.*?)</strong>'
    body = re.sub(title, r'<h2 id="\1">\2. \3</h2>', body, flags=re.DOTALL)
    pieces = re.split(r'<h[1-6] id="([^"]+)">(.*?)</h[1-6]>', body, flags=re.DOTALL)
    if pieces[0].strip():
        out.append(Section(current, page, "", text_of(pieces[0])))
    for name, heading, content in zip(pieces[1::3], pieces[2::3], pieces[3::3], strict=True):
        shown = text_of(heading)
        out.append(Section(f"{current}#{name}", page, "" if shown == page else shown, text_of(content)))
    return out


def text_of(fragment: str) -> str:
    return " ".join(html.unescape(re.sub(r"<[^>]*>", " ", fragment)).split())


# --- the Rust API ---------------------------------------------------------------------------------------


HEAD_PATH = re.compile(r'(\b(?:href|src|data-root-path|data-static-root-path)=")([^"]*)')
BODY_LINK = re.compile(r'(<a\b[^<>]*?\bhref=")([^"<>]*\\[^"<>]*)')


def with_slashes(page: str) -> str:
    """A page of rustdoc with slashes in its paths. On Windows those of nested source files have backslashes, too. A
    browser takes them for slashes, but the script in the head that loads the fonts reads ``\\.`` as a dot. The source
    code that a page shows stays as it is."""

    def fix(m: re.Match[str]) -> str:
        return m[1] + m[2].replace("\\", "/")

    head, end, body = page.partition("</head>")
    return HEAD_PATH.sub(fix, head) + end + BODY_LINK.sub(fix, body)


def copy_rustdoc(out: Path) -> None:
    """The Rust API pages, with the project's icon from this site and a first page, which rustdoc's own
    help and settings pages link to."""
    root = out / "rustdoc"
    shutil.copytree(RUSTDOC, root, dirs_exist_ok=True)
    for page in root.rglob("*.html"):
        text = page.read_text(encoding="utf-8")
        up = "../" * len(page.relative_to(out).parent.parts)
        local = with_slashes(text).replace(f"{SITE}/assets/icon.svg", f"{up}assets/icon.svg")
        if local != text:
            page.write_text(local, encoding="utf-8", newline="\n")
    crates = [
        d.name for d in sorted(root.iterdir()) if (d / "index.html").is_file() and d.name.startswith("chronograph")
    ]
    links = "".join(f'<li><a href="{c}/index.html"><code>{c}</code></a></li>' for c in crates)
    body = f"<h1>Rust API</h1><p>The documentation of the crates, written by rustdoc:</p><ul>{links}</ul>"
    write(root / "index.html", page_html("rustdoc/index.html", "Rust API — Chronograph", body, "", ""))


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
        for file in (ROOT / "site" / sub).rglob("*.html"):
            static_page(out / file.relative_to(ROOT / "site"), out)
    modules = api_reference.collect()
    index = [entry for source in PAGES for entry in render(source, out, modules)]
    index += [entry for module in modules for entry in render_reference(module, modules, out)]
    write(out / "assets" / "search.json", json.dumps(index, ensure_ascii=False, separators=(",", ":")))
    if RUSTDOC.exists():
        copy_rustdoc(out)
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
