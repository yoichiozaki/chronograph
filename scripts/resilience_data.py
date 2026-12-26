#!/usr/bin/env python3
"""Runs the Resilience Lab (``examples/resilience_lab``) with the installed ``chronograph`` package
and writes the report the Resilience Lab page displays, with its provenance. Usage:

    python scripts/resilience_data.py [OUT] [--events N] [--seed S]

The default output is ``build/site/demo/resilience/data.json``; the defaults of the lab are used
for every parameter not given (the full run takes just under two minutes).
"""

from __future__ import annotations

import argparse
import json
import platform
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "examples"))

from resilience_lab.__main__ import positive  # noqa: E402
from resilience_lab.lab import Params, run  # noqa: E402


def main(argv: list[str] | None = None) -> int:
    defaults = Params()
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument(
        "out",
        nargs="?",
        type=Path,
        default=ROOT / "build" / "site" / "demo" / "resilience" / "data.json",
        help="output JSON file (default: build/site/demo/resilience/data.json)",
    )
    ap.add_argument("--events", type=positive, default=defaults.events)
    ap.add_argument("--seed", type=int, default=defaults.seed)
    args = ap.parse_args(argv)
    params = Params(
        seed=args.seed,
        events=args.events,
        quarter_events=min(defaults.quarter_events, args.events),
    )
    report = run(params)
    commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, capture_output=True, text=True)
    report["provenance"] = {
        "commit": commit.stdout.strip() or None,
        "python": platform.python_version(),
        "platform": f"{platform.system()} {platform.machine()}",
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(report, separators=(",", ":"), ensure_ascii=False), encoding="utf-8")
    engine = report["engine"]
    print(
        f"wrote {args.out} ({args.out.stat().st_size // 1024} KiB) in {report['meta']['seconds']} s: "
        f"{engine['evaluations']} evaluations, {engine['snapshots']} snapshots, {engine['merges']} merges"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
