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
