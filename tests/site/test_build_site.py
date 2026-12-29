"""Tests of the site build (scripts/build_site.py). Needs the markdown package, like the build:

    python tests/site/test_build_site.py

Each test builds into a fresh directory under build/ with a stand-in engine; rustdoc is left out.
"""

from __future__ import annotations

import contextlib
import hashlib
import html
import io
import json
import posixpath
import re
import shutil
import struct
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import api_reference
import build_site
import decisions
import third_party_notices
import verify

ROOT = build_site.ROOT

# A WebAssembly header, then bytes no real build produces.
ENGINE = b"\0asm\x01\0\0\0 stand-in engine"

# What rustdoc writes on Windows for a source file two directories below its crate (shortened): the head, with the
# script that loads the fonts, source code that looks like a path, and the page of an item that links to it.
SOURCE_PAGE = "src/chronograph_core/query/standing/keys.rs.html"
SOURCE_CODE = r'let a = &quot;..\../static.files/&quot;; // &lt;a href="..\../x"&gt;'
UP = r"../../..\../"
WINDOWS_RUSTDOC = {
    SOURCE_PAGE: (
        '<!DOCTYPE html><html><head><script>if(window.location.protocol!=="file:")document.head.insertAdjacentHTML('
        '"beforeend","A.ttf.woff2,B.woff2".split(",").map(f=>`<link rel="preload" as="font" type="font/woff2"'
        f'href="{UP}static.files/${{f}}">`).join(""))</script><link rel="stylesheet" href="{UP}static.files/a.css">'
        f'<meta name="rustdoc-vars" data-root-path="{UP}" data-static-root-path="{UP}static.files/">'
        f'<script defer src="{UP}src-files.js"></script></head><body><pre class="rust"><code>'
        f'<a href="#7" id="7">7</a>{SOURCE_CODE}</code></pre></body></html>'
    ),
    "chronograph_core/struct.Keys.html": (
        rf'<html><head></head><body><img src="{build_site.SITE}/assets/icon.svg">'
        r'<a class="src" href="../src/chronograph_core/query\standing/keys.rs.html#7">Source</a></body></html>'
    ),
    **dict.fromkeys(("static.files/A.ttf.woff2", "static.files/B.woff2", "static.files/a.css", "src-files.js"), "x"),
}


class SiteBuild(unittest.TestCase):
    def setUp(self) -> None:
        (ROOT / "build").mkdir(exist_ok=True)
        self.tmp = Path(tempfile.mkdtemp(prefix="test-site-", dir=ROOT / "build"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.out = self.tmp / "site"
        for data in ("demo/data.json", "demo/resilience/data.json"):
            (self.out / data).parent.mkdir(parents=True, exist_ok=True)
            (self.out / data).write_text("{}", encoding="utf-8")
        self.stale = self.out / "playground" / "chronograph.wasm"
        self.stale.parent.mkdir(parents=True)
        self.stale.write_bytes(b"\0asm\x01\0\0\0 engine of an earlier build")

    def build(self, engine: Path) -> tuple[int, str]:
        err = io.StringIO()
        with (
            mock.patch.object(build_site, "ENGINE", engine),
            mock.patch.object(build_site, "RUSTDOC", self.tmp / "no-rustdoc"),
            contextlib.redirect_stdout(io.StringIO()),
            contextlib.redirect_stderr(err),
        ):
            code = build_site.main(["--out", str(self.out)])
        return code, err.getvalue()

    def test_links_preserve_uri_schemes_and_point_to_the_offline_home_page(self) -> None:
        for uri in ("HTTPS://example.org/", "git+ssh://example.org/repo", "a1.b-c:value", "x:value"):
            with self.subTest(uri=uri):
                self.assertEqual(build_site.rewrite_link(uri, "README.md"), uri)
                self.assertEqual(build_site.reference_link(uri), uri)
        for target in (build_site.SITE, build_site.SITE + "/"):
            with self.subTest(target=target):
                self.assertEqual(build_site.rewrite_link(target, "README.md"), "index.html")
                self.assertEqual(build_site.rewrite_link(target, "docs/library.md"), "../index.html")
                self.assertEqual(build_site.reference_link(target), "../../index.html")

    def test_a_missing_engine_stops_the_build_before_it_writes(self) -> None:
        missing = self.tmp / "target" / "chronograph_wasm.wasm"
        code, err = self.build(missing)
        self.assertEqual(code, 1)
        self.assertIn(str(missing), err)
        self.assertEqual(self.stale.read_bytes(), b"\0asm\x01\0\0\0 engine of an earlier build")
        self.assertFalse((self.out / "index.html").exists())
        self.assertFalse((self.out / "playground" / "index.html").exists())

    def test_the_built_engine_replaces_an_earlier_one(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE)
        code, err = self.build(engine)
        self.assertEqual(code, 0, err)
        self.assertEqual(self.stale.read_bytes(), ENGINE)
        self.assertTrue((self.out / "playground" / "chronograph.js").is_file())
        self.assertTrue((self.out / "docs" / "wasm.html").is_file())

    def test_the_engine_ships_with_its_licenses_and_notices(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        # The standard library's crates, as the paths of its panic locations name them.
        engine.write_bytes(
            ENGINE
            + b"/cargo/registry/25cdd57fae9f0462/dlmalloc-0.2.14/src/dlmalloc.rs"
            + b"/rust/deps/hashbrown-0.17.1/src/raw.rs"
        )
        code, err = self.build(engine)
        self.assertEqual(code, 0, err)
        playground = self.out / "playground"
        for name in ("LICENSE-MIT", "LICENSE-APACHE"):
            self.assertEqual((playground / name).read_bytes(), (ROOT / name).read_bytes())
        text = (playground / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
        mit = third_party_notices.mit_permission()
        self.assertIn(f"Copyright (c) The Rust Project Developers\n\n{mit}", text)
        for component in (
            "compiler_builtins",
            "Jorge Aparicio",
            "Sun Microsystems",
            "Alex Crichton",
            "Amanieu",
            "Unicode Character Database",
            "NetworkX Developers",
        ):
            self.assertIn(component, text)
        self.assertNotIn("pyo3", text.lower())
        # The Playground links the three files next to it, so they resolve offline.
        page = (playground / "index.html").read_text(encoding="utf-8")
        links = set(re.findall(r'href="([^":#?]+)"', page))
        for name in ("LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES.txt"):
            self.assertIn(name, links)
            self.assertTrue((playground / name).is_file(), name)
        self.assertIn("playground/THIRD-PARTY-NOTICES.txt", (self.out / "docs" / "wasm.html").read_text("utf-8"))

    def test_an_engine_linking_an_unreviewed_crate_stops_the_build(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE + b"/cargo/registry/0123456789abcdef/left-pad-1.3.0/src/lib.rs")
        code, err = self.build(engine)
        self.assertEqual(code, 1)
        self.assertIn("left-pad 1.3.0", err)
        self.assertFalse((self.out / "playground" / "index.html").exists())

    def test_the_ontology_studio_ships_with_everything_it_loads(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE)
        code, err = self.build(engine)
        self.assertEqual(code, 0, err)
        studio = self.out / "demo" / "ontology"
        page = (studio / "index.html").read_text(encoding="utf-8")
        # No external resource: every script, stylesheet and link of the page except the
        # repository's GitHub links resolves inside the built site, so the page works offline.
        self.assertNotRegex(page, r'<(script|link)[^>]+(src|href)="(https?:)?//')
        refs = set(re.findall(r'(?:href|src)="([^"#?]+)"', page))
        local = {r for r in refs if not r.startswith("https://github.com/")}
        self.assertTrue({"app.js", "app.css", "data/bundle.json", "../../playground/THIRD-PARTY-NOTICES.txt"} <= local)
        for ref in local:
            self.assertTrue((studio / ref).resolve().is_file(), ref)
        # The modules' imports and the URLs they fetch (the engine and the data files).
        for module in ("app.js", "studio.js", "worker.js"):
            text = (studio / module).read_text(encoding="utf-8")
            targets = re.findall(r'from "(\.[^"]+)"', text) + re.findall(r'new URL\("(\.[^"$]+)"', text)
            self.assertTrue(targets, module)
            for target in targets:
                self.assertTrue((studio / target).resolve().is_file(), f"{module}: {target}")
            self.assertNotRegex(text, r'(import|fetch)\s*\(?\s*["\']https?:')
        manifest = json.loads((studio / "data" / "bundle.json").read_text(encoding="utf-8"))
        for name in manifest["files"].values():
            self.assertTrue((studio / "data" / name).is_file(), name)
        self.assertTrue((self.out / "playground" / "chronograph.wasm").is_file())
        doc = (self.out / "docs" / "ontology-studio.html").read_text(encoding="utf-8")
        self.assertIn('href="../demo/ontology/index.html"', doc)

    def test_the_resilience_lab_ships_with_everything_it_loads(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE)
        code, err = self.build(engine)
        self.assertEqual(code, 0, err)
        lab = self.out / "demo" / "resilience"
        page = (lab / "index.html").read_text(encoding="utf-8")
        self.assertNotRegex(page, r'<(script|link)[^>]+(src|href)="(https?:)?//')
        self.assertRegex(page, r'<script type="module" src="app.js">')
        for ref in set(re.findall(r'(?:href|src)="([^"#?]+)"', page)):
            if not ref.startswith("https://github.com/"):
                self.assertTrue((lab / ref).resolve().is_file(), ref)
        imported = {"app.js"}
        for module in ("app.js", "claims.js", "player.js", "report.js", "timeline.js"):
            text = (lab / module).read_text(encoding="utf-8")
            imported.update(re.findall(r'from "\./([^"]+)"', text))
            self.assertNotRegex(text, r'(import|fetch)\s*\(?\s*["\']https?:')
        self.assertEqual(imported, {"app.js", "claims.js", "player.js", "report.js", "timeline.js"})

    def test_constellation_ships_with_everything_it_loads(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE)
        code, err = self.build(engine)
        self.assertEqual(code, 0, err)
        demo = self.out / "demo" / "constellation"
        page = (demo / "index.html").read_text(encoding="utf-8")
        self.assertNotRegex(page, r'<(script|link)[^>]+(src|href)="(https?:)?//')
        for ref in set(re.findall(r'(?:href|src)="([^"#?]+)"', page)):
            if not ref.startswith("https://github.com/"):
                self.assertTrue((demo / ref).resolve().is_file(), ref)
        # The modules reachable from the page and from its worker, and the files they fetch.
        found = {"app.js"}
        queue = ["app.js"]
        while queue:
            text = (demo / queue.pop()).read_text(encoding="utf-8")
            self.assertNotRegex(text, r'(import|fetch)\s*\(?\s*["\']https?:')
            modules = set(re.findall(r'from "\./([^"]+)"', text)) | set(re.findall(r'new URL\("(\w+\.js)"', text))
            queue += sorted(modules - found)
            found |= modules
            for target in re.findall(r'from "(\.\./[^"]+)"|engine: "(\.\./[^"]+)"|fetch\("([^"]+)"\)', text):
                self.assertTrue((demo / "".join(target)).resolve().is_file(), "".join(target))
        self.assertEqual(found, {p.name for p in demo.glob("*.js")})
        doc = (self.out / "docs" / "constellation.html").read_text(encoding="utf-8")
        self.assertIn('href="../demo/constellation/index.html"', doc)
        # The picture: in the README, on the documentation page, and on the cards of shared links.
        self.assertIn('src="../demo/constellation/preview.jpg"', doc)
        self.assertIn('src="demo/constellation/preview.jpg"', (self.out / "index.html").read_text(encoding="utf-8"))
        card = re.search(r'property="og:image" content="https://yoichiozaki\.github\.io/chronograph/([^"]+)"', page)
        assert card is not None
        self.assertTrue((self.out / card.group(1)).is_file())

    def test_every_page_shows_the_icon(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE)
        code, err = self.build(engine)
        self.assertEqual(code, 0, err)
        pages = sorted(self.out.rglob("*.html"))
        self.assertGreater(len(pages), len(build_site.PAGES))
        for page in pages:
            with self.subTest(page.relative_to(self.out).as_posix()):
                text = page.read_text(encoding="utf-8")
                named = dict(re.findall(r'<link rel="(icon|apple-touch-icon)" href="([^"]+)"', text))
                shown = re.findall(r'<a class="brand"[^>]*><img src="([^"]+)" alt=""', text)
                self.assertEqual((len(named), len(shown)), (2, 1))
                for picture in (*named.values(), *shown):
                    self.assertEqual((page.parent / picture).resolve().parent, self.out.resolve() / "assets")
                    self.assertTrue((page.parent / picture).is_file(), picture)
                # Cards of shared links need the full address.
                card = re.search(rf'property="og:image" content="{re.escape(build_site.SITE)}/([^"]+)"', text)
                assert card is not None
                self.assertTrue((self.out / card[1]).is_file(), card[1])
        self.assertIn('<img src="assets/icon.svg" alt="" width="128"', (self.out / "index.html").read_text("utf-8"))
        # The Rust API pages name it by its address on the site.
        for crate in ("core", "wasm", "ext-example"):
            text = (ROOT / "crates" / f"chronograph-{crate}" / "src" / "lib.rs").read_text(encoding="utf-8")
            self.assertEqual(text.count(f'"{build_site.SITE}/assets/icon.svg"'), 2, crate)

    def test_the_pictures_are_made_from_the_current_icon(self) -> None:
        assets = ROOT / "site" / "assets"
        digest = hashlib.sha256((assets / "icon.svg").read_bytes().replace(b"\r\n", b"\n")).hexdigest()
        for name, size in {"icon-48.png": (48, 48), "icon-180.png": (180, 180), "card.jpg": None}.items():
            picture = (assets / name).read_bytes()
            self.assertIn(f"icon.svg sha256 {digest}".encode(), picture, f"run `node scripts/icons.mjs` ({name})")
            if size:
                self.assertEqual(struct.unpack(">II", picture[16:24]), size, name)

    def test_stale_ontology_studio_data_stops_the_build(self) -> None:
        engine = self.tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE)
        data = self.tmp / "studio-data"
        shutil.copytree(ROOT / "site" / "demo" / "ontology" / "data", data)
        (data / "cases.ttl").write_text("# edited by hand\n", encoding="utf-8")
        with mock.patch.object(build_site.ontology_studio_data, "OUT", data):
            code, err = self.build(engine)
        self.assertEqual(code, 1)
        self.assertIn("ontology_studio_data.py", err)
        self.assertIn("cases.ttl", err)
        self.assertFalse((self.out / "demo" / "ontology").exists())


class Pages(unittest.TestCase):
    """One site, built once with a stand-in engine and stand-in Rust API pages."""

    @classmethod
    def setUpClass(cls) -> None:
        (ROOT / "build").mkdir(exist_ok=True)
        tmp = Path(tempfile.mkdtemp(prefix="test-pages-", dir=ROOT / "build"))
        cls.addClassCleanup(shutil.rmtree, tmp, ignore_errors=True)
        cls.out = tmp / "site"
        for data in ("demo/data.json", "demo/resilience/data.json"):
            (cls.out / data).parent.mkdir(parents=True, exist_ok=True)
            (cls.out / data).write_text("{}", encoding="utf-8")
        engine = tmp / "chronograph_wasm.wasm"
        engine.write_bytes(ENGINE)
        icon = f'<img src="{build_site.SITE}/assets/icon.svg">'
        for page in ("chronograph_core/index.html", "chronograph_core/algorithms/index.html", "help.html"):
            (tmp / "doc" / page).parent.mkdir(parents=True, exist_ok=True)
            (tmp / "doc" / page).write_text(f"<html><head></head><body>{icon}</body></html>", encoding="utf-8")
        for page, text in WINDOWS_RUSTDOC.items():
            (tmp / "doc" / page).parent.mkdir(parents=True, exist_ok=True)
            (tmp / "doc" / page).write_text(text, encoding="utf-8")
        with (
            mock.patch.object(build_site, "ENGINE", engine),
            mock.patch.object(build_site, "RUSTDOC", tmp / "doc"),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            code = build_site.main(["--out", str(cls.out)])
        assert code == 0
        cls.pages = {p.relative_to(cls.out).as_posix(): p.read_text(encoding="utf-8") for p in cls.out.rglob("*.html")}

    def links(self, page: str) -> set[tuple[str, str]]:
        """The pages of this site that a page links to, as (path, fragment)."""
        out = set()
        for href in re.findall(r'<a [^>]*?href="([^"]*)"', self.pages[page]):
            path, _, fragment = html.unescape(href).partition("#")
            if not re.match(r"[a-z]+:", path):
                target = posixpath.normpath(posixpath.join(posixpath.dirname(page), path)) if path else page
                out.add((target, fragment))
        return out

    def test_a_bar_in_a_table_has_no_backslash(self) -> None:
        shown = 0
        for page in sorted(self.out.rglob("*.html")):
            for cell in re.findall(r"<td\b.*?</td>", page.read_text(encoding="utf-8"), re.DOTALL):
                self.assertNotIn("\\|", cell, page.name)
                shown += "|" in cell
        self.assertGreater(shown, 3)

    def test_every_link_leads_somewhere(self) -> None:
        ids = {name: set(re.findall(r' id="([^"]+)"', text)) for name, text in self.pages.items()}
        self.assertGreater(len(self.pages), 40)
        for page in self.pages:
            for target, fragment in self.links(page):
                # The stand-in for the Rust API has few pages.
                if target.startswith("rustdoc/") and target not in self.pages:
                    continue
                with self.subTest(page=page, target=target, fragment=fragment):
                    self.assertTrue((self.out / target).is_file(), "no such file")
                    if fragment:
                        self.assertIn(fragment, ids[target])

    def test_the_pages_of_the_packages_lead_here(self) -> None:
        # What PyPI and crates.io show is not next to the files of the repository: its links are absolute,
        # to pages of this site and to files that the repository has.
        project = verify.project_table()
        for source in (project["readme"], f"{verify.CORE}/README.md"):
            text = (ROOT / source).read_text(encoding="utf-8")
            self.assertEqual(verify.check_description(source, text), [])
            targets = verify.link_targets(text)
            self.assertGreater(len(targets), 10)
            for target in (*targets, *project["urls"].values()):
                page, _, fragment = target.removeprefix(f"{build_site.SITE}/").partition("#")
                page += "index.html" if page.endswith("/") or not page else ""
                with self.subTest(source=source, target=target):
                    if target.startswith(f"{build_site.SITE}/"):
                        self.assertTrue((self.out / page).is_file(), "no such page")
                        self.assertTrue(not fragment or f' id="{fragment}"' in self.pages[page], "no such heading")
                    elif target.startswith(f"{build_site.REPO}/blob/main/"):
                        self.assertTrue((ROOT / target.removeprefix(f"{build_site.REPO}/blob/main/")).is_file())

    def test_every_page_can_be_reached_and_every_source_has_a_place(self) -> None:
        seen = {"index.html"}
        queue = ["index.html"]
        while queue:
            found = {target for target, _ in self.links(queue.pop()) if target in self.pages} - seen
            seen |= found
            queue += sorted(found)
        self.assertEqual(set(self.pages) - seen - {n for n in self.pages if n.startswith("rustdoc/")}, set())
        listed = [item for _, items in build_site.GROUPS for item, _ in items]
        self.assertEqual(len(listed), len(set(listed)))
        self.assertEqual(set(build_site.PAGES) - set(listed), set())
        sources = {p.relative_to(ROOT).as_posix() for p in (ROOT / "docs").glob("*.md")}
        self.assertEqual(sources - set(build_site.PAGES), set())

    def test_the_search_knows_every_section_and_every_name(self) -> None:
        entries = json.loads((self.out / "assets" / "search.json").read_text(encoding="utf-8"))
        ids = {name: set(re.findall(r' id="([^"]+)"', text)) for name, text in self.pages.items()}
        for url, page, _, _ in entries:
            path, _, fragment = url.partition("#")
            self.assertTrue(page and path in ids and (not fragment or fragment in ids[path]), url)
        urls = {url for url, *_ in entries}
        for source, page in build_site.PAGES.items():
            headings = {f"{page}#{i}" for i in re.findall(r'<h[1-6] id="([^"]+)"', self.pages[page])}
            self.assertEqual(headings - urls, set(), source)
        named = {heading: (url, text) for url, _, heading, text in entries if url.startswith("docs/reference/")}
        url, text = named["stochastic_block_model"]
        self.assertEqual(url, "docs/reference/generators.html#generators.stochastic_block_model")
        self.assertIn(
            "sizes: Iterable[SupportsIndex], p: Iterable[Iterable[FloatInput]], *, seed: SupportsIndex = 0, "
            "directed: bool = False",
            text,
        )
        self.assertIn("Snapshot.branch", named)

    def test_member_links_lead_to_their_definitions(self) -> None:
        modules = api_reference.collect()
        for module in modules:
            page = self.pages[api_reference.page_of(module.name)]
            definitions = set(re.findall(r'<dt id="([^"]+)">', page))
            links = api_reference.links_of(modules, module)
            for entry in module.entries:
                for member in entry.members:
                    name = f"{entry.name}.{member.name}"
                    anchor = api_reference.anchor(module.name, name)
                    self.assertIn(anchor, definitions)
                    self.assertEqual(links[name], f"#{anchor}")

    def test_the_reference_shows_signatures_with_method_and_cost(self) -> None:
        page = self.pages["docs/reference/algorithms.html"]
        start = page.index('id="algorithms.node2vec_walks"')
        entry = page[start : page.index("</section>", start)]
        for part in (
            "walk_length: SupportsIndex",
            "walks_per_node: SupportsIndex = 1",
            'p: <a href="#type-FloatInput">FloatInput</a> = 1.0',
            "<dt>Method</dt>",
            "<dt>Cost</dt><dd><code>O(n + m",
        ):
            self.assertIn(part, entry)
        self.assertIn('href="chronograph.html#Snapshot"', entry)
        # Every function of the catalogue is on the page, and the catalogue leads there.
        library = self.pages["docs/library.html"]
        for name in re.findall(r"^\| `(\w+)`", (ROOT / "docs" / "library.md").read_text(encoding="utf-8"), re.M):
            self.assertRegex(library, rf'href="../docs/reference/algorithms.html#algorithms.{name}"')

    def test_a_decision_is_found_by_its_number(self) -> None:
        log = (ROOT / "docs" / "decisions.md").read_text(encoding="utf-8")
        page = self.pages["docs/decisions.html"]
        written = re.findall(r"^(\d+)\. \*\*(.+?)\*\*", log, re.MULTILINE | re.DOTALL)
        shown = re.findall(r'<li id="decision-(\d+)" value="(\d+)">\s*(?:<p>)?<strong>(.*?)</strong>', page, re.DOTALL)

        def letters(title: str) -> str:
            return re.sub(r"\W", "", html.unescape(re.sub(r"<[^>]*>", "", title)))

        titles = [(number, value, letters(title)) for number, value, title in shown]
        self.assertEqual(titles, [(number, number, letters(title)) for number, title in written])
        self.assertGreater(len(shown), 90)
        # Every number that a page refers to is a link to it, once the entry is there.
        links = 0
        for name, text in self.pages.items():
            for number, words in re.findall(r'<a href="[^"]*#decision-(\d+)">([^<]*)</a>', text):
                self.assertRegex(words, rf"^(?:[Dd]ecisions?\s+)?{number}$", name)
                links += 1
            rest = re.sub(r"<a\b.*?</a>|<[^>]*>", " ", text, flags=re.DOTALL)
            left = set(decisions.referred(rest)) & {int(number) for number, _ in written}
            self.assertEqual(left, set(), name)
        self.assertGreater(links, 100)
        entries = json.loads((self.out / "assets" / "search.json").read_text(encoding="utf-8"))
        found = [heading for url, _, heading, _ in entries if re.match(r"docs/decisions\.html#decision-\d", url)]
        self.assertEqual([heading.partition(".")[0] for heading in found], [number for number, _ in written])

    def test_a_gap_in_the_decisions_moves_no_number(self) -> None:
        log = (
            "# Log\n\n1. **One.** Refined by decision 7.\n    - a\n\n        1. b\n        2. c\n"
            "7. **Seven.** x\n\n    y\n3. **Three.** decisions 1 and 7, not decision 4\n"
        )
        with tempfile.TemporaryDirectory(dir=ROOT / "build") as tmp:
            root = Path(tmp).resolve()
            for name, text in {
                "pyproject.toml": '[project]\nversion = "1"\n',
                "docs/decisions.md": log,
                "docs/faq.md": "# FAQ\n\n[decisions 1, 3](decisions.md), [decision 4](decisions.md), `decision 3`\n",
            }.items():
                (root / name).parent.mkdir(exist_ok=True)
                (root / name).write_text(text, encoding="utf-8")
            with mock.patch.object(build_site, "ROOT", root):
                for source in ("docs/decisions.md", "docs/faq.md"):
                    build_site.render(source, root / "out", [])
            page = (root / "out" / "docs" / "decisions.html").read_text(encoding="utf-8")
            guide = (root / "out" / "docs" / "faq.html").read_text(encoding="utf-8")
        self.assertEqual(
            re.findall(r'<li id="decision-(\d+)" value="(\d+)">', page), [("1", "1"), ("7", "7"), ("3", "3")]
        )
        self.assertEqual(page.count("<li>"), page.count("<li><a") + 3)  # the list within an entry is as it was
        self.assertIn('Refined by <a href="#decision-7">decision 7</a>.', page)
        both = '<a href="#decision-1">decisions 1</a> and <a href="#decision-7">7</a>, not decision 4'
        self.assertIn(both, page)
        self.assertIn(
            '<a href="../docs/decisions.html#decision-1">decisions 1</a>, <a href="../docs/decisions.html#decision-3">3'
            '</a>, <a href="../docs/decisions.html">decision 4</a>, <code>decision 3</code>',
            guide,
        )

    def test_names_of_other_libraries_do_not_lead_here(self) -> None:
        # "an rdflib `Graph`" led to the Graph of this package: such names need their module in front.
        name = re.compile(
            r"\b(?:rdflib|NetworkX|PyArrow|Polars|pandas|SciPy|NumPy|owlrl|pyshacl)(?:'s|&#x27;s)?\s+"
            r'<a [^>]*href="[^"]*"[^>]*><code>[\w.]+',
            re.IGNORECASE,
        )
        found = {page: names for page, text in self.pages.items() if (names := name.findall(text))}
        self.assertEqual(found, {})
        self.assertIn("rdflib.Graph", self.pages["docs/reference/rdf.html"])

    def test_the_rust_api_uses_the_icon_of_this_site(self) -> None:
        for page, text in self.pages.items():
            if page.startswith("rustdoc/chronograph_core/") or page == "rustdoc/help.html":
                up = "../" * page.count("/")
                self.assertIn(f'<img src="{up}assets/icon.svg">', text)
        self.assertIn('href="chronograph_core/index.html"', self.pages["rustdoc/index.html"])

    def test_the_paths_of_the_rust_api_lead_to_files_on_every_system(self) -> None:
        name = f"rustdoc/{SOURCE_PAGE}"
        head, _, body = self.pages[name].partition("</head>")
        fonts = re.search(r'"beforeend","([^"]+)"', head)
        assert fonts is not None
        paths = re.findall(r'(?:href|src|data-root-path|data-static-root-path)="([^"]+)"', head)
        self.assertEqual(len(paths), 5)
        for path in paths:
            # As JavaScript reads the template: a backslash would be gone.
            for font in fonts[1].split(",") if "${f}" in path else [""]:
                target = posixpath.normpath(posixpath.join(posixpath.dirname(name), path.replace("${f}", font)))
                with self.subTest(path=path, font=font):
                    self.assertNotIn("\\", path)
                    self.assertTrue(target == "rustdoc" or target.startswith("rustdoc/"), target)
                    self.assertTrue((self.out / target).exists(), target)
        self.assertIn(f"</a>{SOURCE_CODE}</code>", body)
        self.assertIn((name, "7"), self.links("rustdoc/chronograph_core/struct.Keys.html"))

    def test_the_pages_share_one_header(self) -> None:
        for page, text in self.pages.items():
            if page.startswith("rustdoc/") and page != "rustdoc/index.html":
                continue
            with self.subTest(page):
                self.assertEqual(text.count('<header class="top">'), 1)
                skip = re.search(r'<a class="skip" href="#([^"]+)"', text)
                assert skip is not None
                self.assertRegex(text, rf'<\w+[^>]* id="{skip[1]}"')
                for target, _ in build_site.DEMOS:
                    self.assertIn((target, ""), self.links(page))
                current = re.findall(r'<a href="([^"]*)" aria-current="page"', text)
                resolved = {posixpath.normpath(posixpath.join(posixpath.dirname(page), c)) for c in current}
                self.assertEqual(resolved, {page} if page != "rustdoc/index.html" else set())


if __name__ == "__main__":
    unittest.main()
