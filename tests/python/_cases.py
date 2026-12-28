"""How many random cases the longest comparisons with other implementations try."""

from __future__ import annotations

import os

# The cases are the same in every run. So scripts/verify.py tries all of them once with every wheel, and one in four
# on the other interpreters that load the same one.
ONE_IN = int(os.environ.get("CHRONOGRAPH_ONE_CASE_IN", "1"))


def some(cases: int) -> int:
    """How many of so many cases this run tries."""
    return cases // ONE_IN
