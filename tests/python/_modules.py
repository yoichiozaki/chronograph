"""Modules that a test takes away or replaces for a moment."""

from __future__ import annotations

import contextlib
import sys
from collections.abc import Iterator, Mapping
from typing import Any


@contextlib.contextmanager
def replaced_modules(replacements: Mapping[str, Any]) -> Iterator[None]:
    """Puts these objects in the places of modules; ``None`` makes the import of one fail, as if it were not installed.

    Afterwards these entries of ``sys.modules`` are as before. All others stay as they are then, unlike with
    ``mock.patch.dict(sys.modules, ...)``, which restores the whole dictionary: what the code under test has imported
    meanwhile would be gone, and a native module such as those of NumPy cannot be loaded again in the same process."""
    before = {name: sys.modules[name] for name in replacements if name in sys.modules}
    sys.modules.update(replacements)
    try:
        yield
    finally:
        for name in replacements:
            sys.modules.pop(name, None)
        sys.modules.update(before)
