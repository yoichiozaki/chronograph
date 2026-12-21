"""Command line: ``python -m resilience_lab [--out FILE] [--events N] ...`` (with ``examples`` on
``sys.path``; ``scripts/resilience_data.py`` does that for the site build)."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from .lab import Params, run


def main(argv: list[str] | None = None) -> int:
    defaults = Params()
    ap = argparse.ArgumentParser(prog="resilience_lab", description=__doc__)
    ap.add_argument("--out", type=Path, default=Path("resilience.json"), help="report file (JSON)")
    ap.add_argument("--seed", type=int, default=defaults.seed)
    ap.add_argument("--density", type=float, default=defaults.density, help="delivery points scale (1.0: about 1,300)")
    ap.add_argument("--events", type=int, default=defaults.events, help="hazard events of the main assessment")
    ap.add_argument("--quarter-events", type=int, default=defaults.quarter_events)
    ap.add_argument("--plan-events", type=int, default=defaults.plan_events)
    ap.add_argument("--budget", type=int, default=defaults.budget, help="investment budget (billion yen)")
    ap.add_argument("--check-every", type=int, default=defaults.check_every, help="verify every k-th evaluation")
    args = ap.parse_args(argv)
    params = Params(
        seed=args.seed,
        density=args.density,
        events=args.events,
        quarter_events=min(args.quarter_events, args.events),
        plan_events=min(args.plan_events, args.events),
        budget=args.budget,
        check_every=args.check_every,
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
