#!/usr/bin/env python3
"""What packs change for a long history: seconds of each operation, and what the repository takes on the disk.

A history of N commits, each of which changes one attribute of one of a hundred nodes, is published in three
ways: commit by commit, the same and then packed, and all at once, which makes a pack. Every copy is compared
with the original.

POSIX:       .venv/bin/python scripts/bench_packs.py [--commits 10000]
PowerShell:  .venv\\Scripts\\python scripts\\bench_packs.py [--commits 10000]

Needs the installed package. The table is Markdown (docs/performance.md, "Long histories in packs").
"""

from __future__ import annotations

import argparse
import os
import shutil
import statistics
import sys
import tempfile
import time
from collections.abc import Callable
from pathlib import Path

import chronograph as cg

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify

WAYS = ("commit by commit", "commit by commit, packed", "at once")


def history(commits: int) -> list[cg.Snapshot]:
    g = cg.Graph()
    for i in range(100):
        g.add_node(f"n{i}")
    line = [g.commit()]
    for i in range(commits - 1):
        branch = line[-1].branch()
        branch.set_node_attr(f"n{i % 100}", "x", i)
        line.append(branch.commit(f"change {i}"))
    return line


def on_disk(path: Path) -> tuple[int, int]:
    """The bytes that the files take, whole blocks where the system tells, and their number."""
    stats = [file.stat() for file in path.rglob("*") if file.is_file()]
    return sum(s.st_blocks * 512 if hasattr(s, "st_blocks") else s.st_size for s in stats), len(stats)


def measure(way: str, line: list[cg.Snapshot], place: Path, reps: int) -> dict[str, str]:
    tip = line[-1]
    repo = cg.Repository.init(place / way)
    cells = {}

    def timed(name: str, call: Callable[[], object], times: int = 1, check: Callable[[], object] = tuple) -> None:
        taken = []
        for _ in range(times):
            start = time.perf_counter()
            call()
            taken.append(time.perf_counter() - start)
            check()
        cells[name] = f"{statistics.median(taken):.3f} s"

    def publish() -> None:
        base = None
        for snapshot in [tip] if way == "at once" else line:
            base = repo.publish("main", snapshot, base=base).commit_id

    def check() -> None:
        copy = cg.Repository(place / "copy")
        if copy.checkout("main").commit_id != tip.commit_id or copy.verify().intact != len(line):
            raise SystemExit("the copy is not the original")
        shutil.rmtree(place / "copy")

    timed("`publish`", publish)
    if "packed" in way:
        timed("`pack`", lambda: repo.pack(min_age_seconds=0))
    size, files = on_disk(place / way)
    timed("`clone_to`", lambda: repo.clone_to(place / "copy"), reps, check)
    timed("`checkout` by a new handle", lambda: cg.Repository(place / way).checkout("main"), reps)
    timed("`verify`", repo.verify, reps)
    timed("`gc`, nothing to delete", repo.gc, reps)
    cells["on the disk"] = f"{size / 1e6:.1f} MB in {files:,} files"
    return cells


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--commits", type=int, default=10_000)
    parser.add_argument("--reps", type=int, default=5, help="repetitions of what can be repeated (median)")
    args = parser.parse_args()
    if args.commits < 2 or args.reps < 1:
        parser.error("two commits and one repetition at least")
    line = history(args.commits)
    place = Path(tempfile.mkdtemp(prefix="chronograph-packs-"))
    try:
        columns = {way: measure(way, line, place, args.reps) for way in WAYS}
    finally:
        shutil.rmtree(place, ignore_errors=True)
    print(f"{args.commits:,} commits, {verify.processor()}, {os.cpu_count()} processors, {sys.platform}\n")
    print(f"| | {' | '.join(WAYS)} |\n|---|{'---|' * len(WAYS)}")
    for name in columns[WAYS[1]]:
        print(f"| {name} | {' | '.join(columns[way].get(name, '') for way in WAYS)} |")
    return 0


if __name__ == "__main__":
    sys.exit(main())
