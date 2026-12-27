"""Command line: ``python -m resilience_lab [--out FILE] [--events N] ...`` (with ``examples`` on
``sys.path``; ``scripts/resilience_data.py`` does that for the site build)."""

from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path

from .lab import Params, run


def positive(text: str) -> int:
    """An ``int`` option that must be at least 1 (argparse reports the option on error)."""
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError(f"must be at least 1, got {value}")
    return value


def non_negative(text: str) -> int:
    """An ``int`` option that must be at least 0."""
    value = int(text)
    if value < 0:
        raise argparse.ArgumentTypeError(f"must be at least 0, got {value}")
    return value


def positive_finite(text: str) -> float:
    """A ``float`` option that must be positive and finite."""
    value = float(text)
    if not (math.isfinite(value) and value > 0):
        raise argparse.ArgumentTypeError(f"must be a positive finite number, got {text}")
    return value


def main(argv: list[str] | None = None) -> int:
    defaults = Params()
    ap = argparse.ArgumentParser(prog="resilience_lab", description=__doc__)
    ap.add_argument("--out", type=Path, default=Path("resilience.json"), help="report file (JSON)")
    ap.add_argument("--seed", type=int, default=defaults.seed)
    ap.add_argument(
        "--density",
        type=positive_finite,
        default=defaults.density,
        help="delivery points scale (1.0: about 1,300)",
    )
    ap.add_argument("--events", type=positive, default=defaults.events, help="hazard events of the main assessment")
    ap.add_argument("--quarter-events", type=positive, default=defaults.quarter_events)
    ap.add_argument(
        "--plan-events",
        type=positive,
        default=defaults.plan_events,
        help="events of each stratified sample in proportion to the strata",
    )
    ap.add_argument(
        "--plan-floor",
        type=non_negative,
        default=defaults.plan_floor,
        help="events per stratum at least (0: some may stay empty; a single event tells no standard error)",
    )
    ap.add_argument(
        "--budget",
        type=non_negative,
        default=defaults.budget,
        help="investment budget (billion yen; 0: nothing is built)",
    )
    ap.add_argument("--check-every", type=positive, default=defaults.check_every, help="verify every k-th evaluation")
    ap.add_argument(
        "--top-events",
        type=non_negative,
        default=defaults.top_events,
        help="worst events reported in detail and replayed with their goods",
    )
    ap.add_argument(
        "--exact-limit",
        type=non_negative,
        default=defaults.exact_limit,
        help="plans the branch-and-bound search may evaluate per budget (0: no exact search)",
    )
    ap.add_argument(
        "--replay-years",
        type=positive,
        default=defaults.replay_years,
        help="simulated years the replayed ones are picked from",
    )
    ap.add_argument(
        "--replay-per-kind",
        type=non_negative,
        default=defaults.replay_per_kind,
        help="events of each hazard replayed with their goods, besides the worst ones",
    )
    args = ap.parse_args(argv)
    params = Params(
        seed=args.seed,
        density=args.density,
        events=args.events,
        quarter_events=args.quarter_events,
        plan_events=args.plan_events,
        plan_floor=args.plan_floor,
        budget=args.budget,
        check_every=args.check_every,
        top_events=args.top_events,
        exact_limit=args.exact_limit,
        replay_years=args.replay_years,
        replay_per_kind=args.replay_per_kind,
    )
    report = run(params)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, separators=(",", ":"), ensure_ascii=False), encoding="utf-8")
    meta, engine = report["meta"], report["engine"]
    print(
        f"wrote {args.out} in {meta['seconds']} s: {engine['evaluations']} evaluations, "
        f"{engine['snapshots']} snapshots, {engine['merges']} merges, {engine['conflicts']} conflicts"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
