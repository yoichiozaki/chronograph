"""Runs every ``python`` code block of the README and of ``docs/*.md`` against the installed
package. The blocks of one file share a namespace and run in order, like a notebook, so a page can
build on its earlier examples. Tracebacks point at the Markdown line of the failing statement.

Blocks that import NetworkX are skipped when it is not installed, unless
``CHRONOGRAPH_REQUIRE_NETWORKX=1`` (set by ``scripts/verify.py`` and CI).
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import os
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PAGES = [ROOT / "README.md", *sorted((ROOT / "docs").glob("*.md"))]
FENCE = re.compile(r"^```python\n(.*?)^```", re.MULTILINE | re.DOTALL)
HAVE_NETWORKX = importlib.util.find_spec("networkx") is not None
REQUIRE_NETWORKX = os.environ.get("CHRONOGRAPH_REQUIRE_NETWORKX") == "1"


def blocks(path: Path) -> list[tuple[int, str]]:
    text = path.read_text(encoding="utf-8")
    return [(text.count("\n", 0, m.start()) + 2, m.group(1)) for m in FENCE.finditer(text)]


class Documentation(unittest.TestCase):
    def test_pages_have_examples(self) -> None:
        counts = {path.name: len(blocks(path)) for path in PAGES}
        for page in ("README.md", "python-api.md", "recipes.md"):
            self.assertGreater(counts.get(page, 0), 1, counts)

    def test_library_page_lists_every_function(self) -> None:
        from chronograph import algorithms, generators

        text = (ROOT / "docs" / "library.md").read_text(encoding="utf-8")
        missing = [name for name in [*algorithms.__all__, *generators.__all__] if f"`{name}`" not in text]
        self.assertEqual(missing, [])

    def test_error_table_lists_every_core_error(self) -> None:
        source = (ROOT / "crates" / "chronograph-core" / "src" / "error.rs").read_text(encoding="utf-8")
        body = source.split("pub enum Error {", 1)[1].split("\n}\n", 1)[0]
        variants = re.findall(r"^    ([A-Z]\w+)", body, re.MULTILINE)
        text = (ROOT / "docs" / "semantics.md").read_text(encoding="utf-8")
        rows = "\n".join(line for line in text.split("\n## Errors\n", 1)[1].splitlines() if line.startswith("|"))
        self.assertGreater(len(variants), 40)
        self.assertEqual([v for v in variants if not re.search(rf"`{v}\b", rows)], [])

    def test_api_reference_names_the_real_parameters(self) -> None:
        # Every signature (or example call with keywords) written as `name(params)` in the Python
        # API reference must fit a member of that name: its parameter names exist in that order,
        # keyword-only exactly when they follow a `*`.
        import inspect

        import chronograph as cg

        def fits(documented: list[tuple[str, bool]], found: list[tuple[str, bool]]) -> bool:
            rest = iter(found)
            return all(any(item == candidate for candidate in rest) for item in documented)

        owners: list[object] = [cg, cg.Graph, cg.Snapshot, cg.Diff, cg.Paths, cg.Components, cg.StrongComponents]
        owners += [cg.Triangles, cg.CoreNumbers, cg.MaxFlow, cg.PageRankIndex, cg.LocalIndex, cg.PageRankResult]
        owners += [cg.LabelPropagationResult, cg.QueryResult, cg.Repository, cg.RemoteRepository, cg.RepositoryServer]
        owners += [cg.SpanningForest, cg.Dominators]
        text = (ROOT / "docs" / "python-api.md").read_text(encoding="utf-8")
        checked = 0
        for name, params in re.findall(r"`(?:cg\.)?(\w+)\(([^`()]*)\)`", text):
            documented: list[tuple[str, bool]] = []
            keyword_only = False
            for part in (p.strip() for p in params.split(",")):
                if part == "*":
                    keyword_only = True
                elif part:
                    documented.append((part.split("=")[0].strip(), keyword_only))
            if not all(n.isidentifier() for n, _ in documented):
                continue  # an example call with positional values
            members = [getattr(owner, name) for owner in owners if callable(getattr(owner, name, None))]
            if not members:
                continue  # a built-in such as len(s)
            actual = []
            for member in members:
                parameters = [p for p in inspect.signature(member).parameters.values() if p.name != "self"]
                actual.append([(p.name, p.kind is inspect.Parameter.KEYWORD_ONLY) for p in parameters])
            with self.subTest(signature=f"{name}({params})"):
                self.assertTrue(any(fits(documented, found) for found in actual), actual)
            checked += 1
        self.assertGreater(checked, 80)

    def test_python_blocks_run(self) -> None:
        for path in PAGES:
            found = blocks(path)
            if not found:
                continue
            with self.subTest(page=path.name):
                namespace: dict[str, object] = {"__name__": f"docs_{path.stem.replace('-', '_')}"}
                for line, code in found:
                    if "networkx" in code and not HAVE_NETWORKX:
                        if REQUIRE_NETWORKX:
                            self.fail(f"{path.name}:{line} needs networkx, which is not installed")
                        break
                    with contextlib.redirect_stdout(io.StringIO()):
                        exec(compile("\n" * (line - 1) + code, str(path), "exec"), namespace)


if __name__ == "__main__":
    unittest.main()
