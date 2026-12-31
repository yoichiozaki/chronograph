#!/usr/bin/env python3
"""Follow one stream of changes with both shortest-path policies, in separate, long-lived processes.

Install the wheel and NetworkX (also psutil outside Linux). The driver owns the edit plan, the
NetworkX graph and the measurements. Only the two workers' resident sizes are sampled.

    python scripts/bench_stream.py --size small --windows 2
    python scripts/bench_stream.py --seconds 10800
    python scripts/bench_stream.py --windows N    # replay the N complete windows of a timed run
    python scripts/bench_stream.py --update-docs build/bench/<run>
"""

from __future__ import annotations

import argparse
import datetime as dt
import importlib.metadata
import json
import multiprocessing
import platform
import random
import sys
import time
from collections import Counter
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from multiprocessing.connection import Connection
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_alternatives as roads
import bench_library
import bench_report
import verify

POLICIES = ("conservative", "dynamic")
FILES = ("manifest.json", "windows.jsonl", "summary.md")


def windows(size: roads.Size) -> Iterator[list[roads.Edit]]:
    """Use the road benchmark's draws, but keep the density fixed and count only real changes."""
    if size.events < 4 or size.events % 4:
        raise ValueError("a window needs a positive multiple of four edits")
    rng, arcs = random.Random(13), dict(roads.network(size))
    while True:
        keys, edits = list(arcs), []
        left = dict.fromkeys(("add", "remove", "increase", "decrease"), size.events // 4)
        while len(edits) < size.events:
            edit = roads.random_edit(rng, arcs, keys, size.nodes)
            kind, u, v, w = edit
            if kind == "set":
                if w == arcs[u, v]:
                    continue
                kind = "increase" if w > arcs[u, v] else "decrease"
            if not left[kind]:
                continue
            left[kind] -= 1
            if kind == "remove":
                del arcs[u, v]
            else:
                arcs[u, v] = w
                if kind == "add":
                    keys.append((u, v))
            edits.append(edit)
        yield edits


@dataclass
class Sample:
    ns: list[int] = field(default_factory=list)
    rebuilds: Counter[str] = field(default_factory=Counter)
    cut_ns: int = 0
    rss: int = 0


@dataclass
class Reply:
    sample: Sample
    probes: list[int | None]
    distances: dict[str, int]


def measure(pipe: Connection, size: roads.Size, policy: str) -> None:
    import chronograph as cg

    index = cg.sssp(roads.chronograph_network(size).without_history(), roads.name(0), policy=policy)
    roads.network.cache_clear()
    work, far = index.snapshot.branch(), roads.name(size.nodes // 2)
    pipe.send(int(roads.resident()))
    while True:
        try:
            edits = pipe.recv()
        except EOFError:
            return
        sample, probes = Sample(), []
        for edit in edits:
            start = time.perf_counter_ns()
            roads.edit_chronograph(work, [edit])
            index = index.at(work.commit())
            distance = index.distance_to(far)
            sample.ns.append(time.perf_counter_ns() - start)
            probes.append(distance)
            stats = index.stats
            if stats["version_steps"] != 1 or stats["changed_edges"] != 1:
                raise ValueError(f"{policy}: expected one change for {edit}, got {stats}")
            if index.mode == "rebuild" and stats["reason"]:
                if policy == "dynamic":
                    if not stats["reason"].startswith("more than half"):
                        raise ValueError(f"unexpected rebuild: {stats}")
                    sample.rebuilds["over half"] += 1
                else:
                    sample.rebuilds["removal" if edit[0] == "remove" else "increase"] += 1
            elif index.mode != "incremental" or stats["reason"] is not None:
                raise ValueError(f"{policy}: unexpected mode or reason: {stats}")

        start = time.perf_counter_ns()
        index = index.at(index.snapshot.without_history())
        work = index.snapshot.branch()
        sample.cut_ns = time.perf_counter_ns() - start
        sample.rss = int(roads.resident())
        pipe.send(Reply(sample, probes, index.distances()))


@contextmanager
def worker(size: roads.Size, policy: str) -> Iterator[Connection]:
    ctx = multiprocessing.get_context("spawn")
    driver, child = ctx.Pipe()
    process = ctx.Process(target=measure, args=(child, size, policy))
    process.start()
    child.close()
    try:
        yield driver
    finally:
        driver.close()
        process.join()
    if process.exitcode:
        raise RuntimeError(f"{policy} worker exited with {process.exitcode}")


def check(
    number: int,
    replies: dict[str, Reply],
    expected: dict[str, int],
) -> None:
    if replies["conservative"].probes != replies["dynamic"].probes:
        raise ValueError(f"window {number}: the two policies disagree on a probe")
    for policy in POLICIES:
        if replies[policy].distances != expected:
            raise ValueError(f"window {number}: {policy} distances disagree with NetworkX")


def percentile(times: Counter[int], percent: int) -> int:
    """Nearest rank over all events, not a percentile of window percentiles."""
    rank = (times.total() * percent + 99) // 100
    for us in sorted(times):
        rank -= times[us]
        if rank <= 0:
            return us
    raise ValueError("no observations")


@dataclass
class Totals:
    start_rss: int
    times: Counter[int] = field(default_factory=Counter)
    rebuilds: Counter[str] = field(default_factory=Counter)
    ns: int = 0
    max_cut_ns: int = 0
    last_rss: int = 0
    high_rss: int = 0

    def add(self, sample: Sample) -> int:
        times = Counter((ns + 999) // 1000 for ns in sample.ns)
        self.times.update(times)
        self.rebuilds.update(sample.rebuilds)
        self.ns += sum(sample.ns)
        self.max_cut_ns = max(self.max_cut_ns, sample.cut_ns)
        self.last_rss = sample.rss
        self.high_rss = max(self.start_rss, self.high_rss, sample.rss)
        return percentile(times, 99)

    def row(self, policy: str) -> str:
        count, rebuilt = self.times.total(), self.rebuilds.total()
        times = " | ".join(f"{percentile(self.times, p):,}" for p in (50, 95, 99))
        reasons = ", ".join(f"{n:,} {why}" for why, n in sorted(self.rebuilds.items())) or "none"
        rss = " / ".join(f"{value / 2**20:.1f}" for value in (self.start_rss, self.last_rss, self.high_rss))
        return (
            f"| `{policy}` | {times} | {count * 1e9 / self.ns:,.0f} | {rebuilt:,} ({rebuilt / count:.4%}) | "
            f"{reasons} | {rss} | {self.max_cut_ns / 1e6:.2f} |"
        )


def run(args: argparse.Namespace) -> Path:
    import networkx as nx

    size = roads.SIZES[args.size]
    graph = roads.networkx_network(size)
    now = dt.datetime.now(dt.UTC)
    out = verify.new_directory(verify.ROOT / "build" / "bench", f"stream-{now:%Y%m%dT%H%M%SZ}")
    print(f"[bench_stream] {out}", flush=True)
    meta = {
        "start": now.isoformat(),
        "commit": bench_library.git_commit(),
        "cpu": verify.processor(),
        "system": platform.platform(),
        "python": platform.python_version(),
        "chronograph": importlib.metadata.version(roads.CHRONOGRAPH),
        "networkx": nx.__version__,
        "size": args.size,
        "argv": sys.argv,
    }
    trend = []
    with (
        worker(size, POLICIES[0]) as a,
        worker(size, POLICIES[1]) as b,
        (out / "windows.jsonl").open("w", encoding="utf-8", newline="\n") as raw,
    ):
        pipes = dict(zip(POLICIES, (a, b), strict=True))
        totals = {policy: Totals(pipe.recv()) for policy, pipe in pipes.items()}
        start = time.perf_counter()
        for number, edits in enumerate(windows(size), 1):
            replies: dict[str, Reply] = {}
            for policy in POLICIES if number % 2 else reversed(POLICIES):
                pipes[policy].send(edits)
                replies[policy] = pipes[policy].recv()
            roads.edit_networkx(graph, edits)
            correct = nx.single_source_dijkstra_path_length(graph, 0, backend="networkx")
            expected = {roads.name(node): distance for node, distance in correct.items()}
            check(number, replies, expected)
            probes = replies["conservative"].probes
            if len(probes) != size.events or probes[-1] != correct.get(size.nodes // 2):
                raise ValueError(f"window {number}: missing probes or wrong final probe")
            if replies["conservative"].sample.rebuilds != {"removal": size.events // 4, "increase": size.events // 4}:
                raise ValueError(f"window {number}: unexpected conservative rebuilds")
            elapsed = time.perf_counter() - start
            done = elapsed >= args.seconds if args.seconds else number == args.windows
            record: dict[str, object] = {
                "window": number,
                "elapsed_s": elapsed,
                "edits": edits,
                "probes": probes,
                "checked_nodes": size.nodes,
                "reachable": len(correct),
            }
            row = f"| {elapsed:,.1f} | {number:,} |"
            for policy, total in totals.items():
                sample = replies[policy].sample
                if len(sample.ns) != size.events or min(sample.ns) <= 0:
                    raise ValueError(f"window {number}: missing or invalid times for {policy}")
                p99 = total.add(sample)
                record[policy] = {**vars(sample), "p99_us": p99}
                row += f" {p99:,} | {sample.rss / 2**20:.1f} |"
            print(json.dumps(record, separators=(",", ":")), file=raw, flush=True)
            if elapsed >= len(trend) * 1800 or done:
                trend.append(row)
            if number == 1 or number % 25 == 0:
                print(f"[bench_stream] {elapsed:.1f} s: {number * size.events:,} paired updates checked", flush=True)
            if done:
                break

    meta.update(windows=number, elapsed_s=elapsed, start_rss={p: t.start_rss for p, t in totals.items()})
    (out / "manifest.json").write_text(json.dumps(meta, indent=2), encoding="utf-8", newline="\n")
    summary = [
        f"{now:%Y-%m-%d} UTC, `{meta['commit']}`, {meta['system']}, {meta['cpu']}, CPython {meta['python']}, "
        f"Chronograph {meta['chronograph']}, NetworkX {meta['networkx']}.",
        "",
        f"{size.nodes:,} vertices, {size.arcs:,} directed edges at each boundary. "
        f"{elapsed:,.3f} s for both policies and checks: {number:,} windows of {size.events:,} edits, "
        f"{number * size.events:,} updates per policy. All probes agreed; all distances agreed with NetworkX "
        "at every window boundary.",
        "",
        "| Policy | p50 us | p95 us | p99 us | Timed edits/s | Rebuilds | Reasons | "
        "RSS MiB, start / end / highest sample | Longest cut, ms |",
        "|---|---:|---:|---:|---:|---:|---|---:|---:|",
        *(total.row(policy) for policy, total in totals.items()),
        "",
        "First window, then one at each half hour and the last. The p99 is for that window alone.",
        "",
        "| Elapsed s | Window | Conservative p99 us | RSS MiB | Dynamic p99 us | RSS MiB |",
        "|---:|---:|---:|---:|---:|---:|",
        *trend,
    ]
    (out / "summary.md").write_text("\n".join(summary) + "\n", encoding="utf-8", newline="\n")
    verify.write_sums(out, [out / name for name in FILES])
    return out


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--size", choices=roads.SIZES, default="full")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--windows", type=roads.positive, help="exact number of windows to replay")
    mode.add_argument("--seconds", type=roads.positive, help="minimum wall time, finishing the last window")
    mode.add_argument("--update-docs", type=Path, metavar="RUN", help="copy a checked table to docs/performance.md")
    args = parser.parse_args(argv)
    if out := args.update_docs:
        files = [out / name for name in FILES]
        missing = [f"missing {path}" for path in files if not path.is_file()]
        if problems := missing or verify.sum_problems(out, files, True):
            parser.error("; ".join(problems))
        bench_report.update_doc_section("stream", (out / "summary.md").read_text(encoding="utf-8"))
    else:
        print((run(args) / "summary.md").read_text(encoding="utf-8"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
