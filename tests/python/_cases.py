"""How many random cases the longest comparisons with other implementations try."""

from __future__ import annotations

import os

# The cases are the same in every run. So scripts/verify.py tries all of them once with every wheel, and one in four
# on the other interpreters that load the same one.
ONE_IN = int(os.environ.get("CHRONOGRAPH_ONE_CASE_IN", "1"))


def some(cases: int) -> int:
    """How many of so many cases this run tries."""
    return cases // ONE_IN


def seeds(cases: int) -> range:
    """The seeds of so many random cases. A campaign tries others: the tests of the core have the same variables."""
    first = int(os.environ.get("CHRONOGRAPH_PROPTEST_SEED", "0"))
    return range(first, first + int(os.environ.get("CHRONOGRAPH_PROPTEST_CASES", some(cases))))
