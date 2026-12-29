"""Runs the tests of `cargo test` with several test programs at a time:

    python scripts/parallel_cargo_test.py --locked --profile release-tests

cargo runs one program after the other, and near the end of each most processors have nothing to do. This lets cargo
build the programs, starts them where cargo would, and then lets cargo run the examples in the documentation. It takes
the build options, test name and harness arguments of `cargo test`, and prints each program's output in full when it
ends. If nothing ends for a minute, it says what runs, with what that has printed so far. All programs run, whatever
the others say.
"""

from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import tempfile
import time
from collections.abc import Iterator, Sequence
from concurrent.futures import FIRST_COMPLETED, ThreadPoolExecutor, wait
from dataclasses import dataclass
from pathlib import Path

# So many programs run at a time. More of them were slower on machines with four processors, and take more memory.
AT_ONCE = 4
# After so many seconds without an end it says what runs.
PATIENCE = 60.0
# The exit code of cargo if a test fails.
FAILED = 101
NAMED_TARGETS = {"--bin", "--example", "--test", "--bench"}
TARGETS = NAMED_TARGETS | {"--lib", "--bins", "--examples", "--tests", "--benches", "--all-targets"}
# Only separate option values can be mistaken for a test name. Cargo validates the options itself.
WITH_VALUE = NAMED_TARGETS | {
    "-p",
    "--package",
    "--exclude",
    "-F",
    "--features",
    "-j",
    "--jobs",
    "--profile",
    "--target",
    "--target-dir",
    "-m",
    "--manifest-path",
    "--color",
    "--config",
    "--message-format",
    "-Z",
}


@dataclass(frozen=True)
class Program:
    """A test program of a package, named by its target (`lib` for the library)."""

    package: str
    target: str
    command: tuple[str, ...]
    directory: Path  # in which cargo starts it

    @property
    def name(self) -> str:
        return f"{self.package} {self.target}"


@dataclass
class Run:
    """A program that has been started, and what it prints."""

    program: Program
    output: Path
    begun: float = 0.0
    seconds: float = 0.0
    read: int = 0
    code: int | None = None

    def __call__(self) -> None:
        self.begun = time.monotonic()
        with self.output.open("wb") as output:
            command, directory = self.program.command, self.program.directory
            self.code = subprocess.run(
                command, cwd=directory, stdin=subprocess.DEVNULL, stdout=output, stderr=subprocess.STDOUT
            ).returncode
        self.seconds = time.monotonic() - self.begun

    def printed(self) -> str:
        """What it has printed since the last time."""
        data = self.output.read_bytes()[self.read :] if self.output.exists() else b""
        self.read += len(data)
        return data.decode("utf-8", errors="replace").replace("\r\n", "\n")


def programs(messages: str, arguments: Sequence[str] = ()) -> list[Program]:
    """The test programs that a build has made, from its messages (`--message-format=json`)."""
    found = []
    for line in messages.splitlines():
        message = json.loads(line) if line.startswith("{") else {}
        if message.get("reason") == "compiler-artifact" and message["executable"] and message["profile"]["test"]:
            directory, target = Path(message["manifest_path"]).parent, message["target"]
            name = target["name"] if target["kind"][0] in {"test", "bin", "example", "bench"} else "lib"
            found.append(Program(directory.name, name, (message["executable"], *arguments), directory))
    return found


def run_all(tests: Sequence[Program], jobs: int) -> Iterator[tuple[Run, str]]:
    """Runs the programs in this order, so many at a time. Yields each one when it has ended, with what it has printed
    and nobody has shown yet."""
    with (
        tempfile.TemporaryDirectory(prefix="cargo test ", ignore_cleanup_errors=True) as directory,
        ThreadPoolExecutor(jobs) as pool,
    ):
        started = [Run(test, Path(directory) / str(i)) for i, test in enumerate(tests)]
        running = {pool.submit(run): run for run in started}
        while running:
            ended, _ = wait(running, PATIENCE, FIRST_COMPLETED)
            for run in running.values() if not ended else ():
                if run.output.exists():
                    seconds = time.monotonic() - run.begun
                    print(f"[{run.program.name} has been running for {seconds:.0f} s]\n{run.printed()}", flush=True)
            for future in ended:
                run = running.pop(future)
                future.result()
                yield run, run.printed()


def main(argv: Sequence[str], cargo: Sequence[str] = ("cargo",)) -> int:
    for stream in (sys.stdout, sys.stderr):
        if isinstance(stream, io.TextIOWrapper):
            stream.reconfigure(errors="backslashreplace")
    split = argv.index("--") if "--" in argv else len(argv)
    options = argv[:split]
    test = [*cargo, "test", *options]
    if "--doc" in options or "--no-run" in options:
        return subprocess.run([*cargo, "test", *argv]).returncode
    arguments = []
    selected = False
    remaining = iter(options)
    for option in remaining:
        if option.partition("=")[0] in TARGETS:
            selected = True
        if option in WITH_VALUE:
            next(remaining, None)
        elif not option.startswith("-"):
            arguments.append(option)
    arguments.extend(argv[split + 1 :])
    build = subprocess.run(
        [*test, "--no-run", "--message-format=json-render-diagnostics"], stdout=subprocess.PIPE, encoding="utf-8"
    )
    if build.returncode:
        return build.returncode
    # The unit tests are in the largest program by far, and take longest. The others fill the time beside them.
    tests = sorted(programs(build.stdout, arguments), key=lambda test: -Path(test.command[0]).stat().st_size)
    processors = os.cpu_count() or 1
    jobs = min(AT_ONCE, processors)
    # On a machine with many processors, at most two tests for each: every one of them needs memory.
    os.environ.setdefault("RUST_TEST_THREADS", str(max(4, processors // 2)))
    begin = time.monotonic()
    runs = []
    for run, printed in run_all(tests, jobs):
        print(f"     Running {run.program.name} ({run.program.command[0]})\n{printed}", flush=True)
        runs.append(run)
    seconds = time.monotonic() - begin
    print(f"{len(runs)} test programs, {jobs} at a time, in {seconds:.1f} s. The longest:")
    for run in sorted(runs, key=lambda run: -run.seconds)[:10]:
        print(f"{run.seconds:8.1f} s  {run.program.name}")
    sys.stdout.flush()
    examples = 0 if selected else subprocess.run([*test, "--doc", *argv[split:]]).returncode
    failed = [f"{run.program.name} (exit code {run.code})" for run in runs if run.code]
    if failed:
        print(f"error: {len(failed)} of {len(runs)} test programs failed: {', '.join(failed)}", flush=True)
    return FAILED if failed else examples


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
