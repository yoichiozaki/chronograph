"""What the scripts that refresh the vendored W3C test suites (``vendor_w3c_*.py``) have in common.
A suite is replaced as a whole or not at all: first every file must be in the clone, unchanged, then
all are copied beside the old suite, and only then the two change places. Standard library and git
only."""

from __future__ import annotations

import hashlib
import os
import re
import shutil
import subprocess
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path

# The directory beside the suites in which the new ones are put together. Only a run that is killed
# leaves it; if that happened while the suites changed places, the old ones are in its directory `old`.
STAGING = ".refresh"

STRINGS = re.compile(r'"""(?:[^"\\]|\\.|"(?!""))*"""|"(?:[^"\\\n]|\\.)*"', re.DOTALL)


class Clone:
    """A clone of the repository ``name``, at the commit that is checked out."""

    def __init__(self, path: Path, name: str) -> None:
        self.name = name
        self.root = path.resolve()
        try:
            top, self.commit = self._git("rev-parse", "--show-toplevel", "HEAD").splitlines()
        except (OSError, subprocess.CalledProcessError) as error:
            reason = str(getattr(error, "stderr", None) or error).strip()
            raise SystemExit(f"{path} is not a git clone of {name}: {reason}") from None
        if not os.path.samefile(top, self.root):
            raise SystemExit(f"{path} is not a git clone of {name}, but a part of {top}")
        entries = self._git("ls-tree", "-r", "-z", "HEAD").split("\0")
        self.blobs = {file: info.split()[2] for info, _, file in (e.partition("\t") for e in entries if e)}

    def _git(self, *args: str) -> str:
        argv = ["git", "-C", str(self.root), *args]
        return subprocess.run(argv, capture_output=True, encoding="utf-8", check=True).stdout

    def published(self, file: Path, data: bytes) -> bool:
        """Whether ``data`` is what the commit has as ``file``: not edited, and without other line
        endings (``core.autocrlf``)."""
        blob = hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()
        return self.blobs.get(file.relative_to(self.root).as_posix()) == blob


@dataclass(frozen=True)
class Suite:
    """The new content of the directory ``name``: ``files`` of ``clone``, all below ``source``."""

    name: str
    clone: Clone
    source: Path
    files: frozenset[Path]


def code(manifest: Path) -> str:
    """A Turtle manifest without comment lines and string literals, which may mention other files."""
    lines = manifest.read_text(encoding="utf-8").splitlines()
    return STRINGS.sub('""', "\n".join(line for line in lines if not line.lstrip().startswith("#")))


def with_tests(manifest: Path, files: set[Path]) -> set[Path]:
    """``files``, which a manifest names: more than the manifest itself, unless it does not exist."""
    if files == {manifest} and manifest.is_file():
        raise SystemExit(f"{manifest} names no test. Nothing was changed.")
    return files


def refresh(dest: Path, suites: Sequence[Suite]) -> None:
    """Replaces the directories ``dest/<name>`` by the suites and says what was copied. When a file is
    missing or differs from the commit, or anything else fails, ``dest`` is as it was before."""
    for suite in suites:
        missing = sorted(file for file in suite.files if not file.is_file())
        if missing:
            others = f", like {len(missing) - 1} others" if missing[1:] else ""
            clone = f"is {suite.clone.root} a clone of {suite.clone.name}?"
            raise SystemExit(f"{missing[0]} is missing{others}: {clone} Nothing was changed.")
    staging = dest / STAGING
    try:
        staging.mkdir(parents=True)
    except FileExistsError:
        raise SystemExit(f"{staging} is left from a run that was killed: see `old` in it, then remove it") from None
    old, new = staging / "old", staging / "new"
    old.mkdir()
    copied = size = 0
    done = False
    try:
        for suite in suites:
            for file in sorted(suite.files):
                copy = new / suite.name / file.relative_to(suite.source)
                copy.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(file, copy)
                data = copy.read_bytes()
                if not suite.clone.published(file, data):
                    why = f"differs from commit {suite.clone.commit}: edited, or converted by core.autocrlf"
                    raise SystemExit(f"{file} {why}. Nothing was changed.")
                copied += 1
                size += len(data)
        exchange([suite.name for suite in suites], dest, new, old)
        done = True
    finally:
        # If the old suites could not be moved back, they are still in `old`.
        if done or not any(old.iterdir()):
            shutil.rmtree(staging)
    print(f"copied {copied} files ({size} bytes) into {dest}")
    for clone in dict.fromkeys(suite.clone for suite in suites):
        print(f"{clone.name}: {clone.commit}")


def exchange(names: Sequence[str], dest: Path, new: Path, old: Path) -> None:
    """Moves every ``dest/<name>`` to ``old`` and ``new/<name>`` to ``dest``; undoes that if one of the
    moves fails."""
    moves = [(dest / name, old / name) for name in names if (dest / name).exists()]
    moves += [(new / name, dest / name) for name in names]
    started = []
    try:
        for source, target in moves:
            started.append((source, target))
            source.rename(target)
    except BaseException:
        for source, target in reversed(started):
            if not source.exists():
                target.rename(source)
        raise
