#!/usr/bin/env python3
"""Writes reports of the Resilience Lab with other parameters than the site's. The page must be as
true about them as about its own, so its tests take them, too:

    python tests/site/lab_reports.py [DIRECTORY]     # default: build/lab
    node tests/site/resilience_lab.mjs build/lab/quiet.json
    node tests/site/resilience_lab_browser.mjs build/site build/lab/*.json

It needs an installed ``chronograph``. The networks are small, and each report takes a second or two.
"""

from __future__ import annotations

import json
import sys
from dataclasses import replace
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "examples"))

from resilience_lab.lab import Params, run  # noqa: E402

SMALL = Params(density=0.03, events=1, plan_events=60, plan_floor=0, exact_limit=0, replay_years=500, replay_per_kind=0)
REPORTS = {
    # The depot that closes would leave its customers short, so lanes are widened for them.
    "depot": replace(SMALL, seed=0),
    # The only event of the main sample costs nothing, and in the worst year damage overlaps.
    "quiet": replace(SMALL, seed=1),
    # One event in every stratum, which tells no standard error, and nothing to build with.
    "singles": replace(SMALL, seed=7, density=0.05, plan_events=1, plan_floor=1, budget=0, replay_years=1),
    # A flood and a snowfall that cost deliveries, without their goods.
    "coarse": replace(SMALL, seed=3, events=7, plan_events=30, exact_limit=1, budget=30, replay_years=2, top_events=0),
    # An earthquake that hits nothing but a lane of the plan, for 60 days.
    "coast": replace(SMALL, seed=28, density=0.02, events=63, plan_events=24, plan_floor=2, budget=600, top_events=0),
    # A loss that comes exactly once in two years: the sum of its rates is a rounding below a half.
    "level": replace(SMALL, seed=5, events=19, plan_events=12, exact_limit=8, budget=57, replay_years=17),
    # Integers that a float would round.
    "digits": replace(SMALL, seed=2**53 + 1, budget=2**53 + 1, replay_years=1),
}


def main(argv: list[str]) -> int:
    out = Path(argv[0]) if argv else ROOT / "build" / "lab"
    out.mkdir(parents=True, exist_ok=True)
    for name, params in REPORTS.items():
        path = out / f"{name}.json"
        path.write_text(json.dumps(run(params), separators=(",", ":"), ensure_ascii=False), encoding="utf-8")
        print(f"wrote {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
