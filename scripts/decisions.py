"""The entries of the decision log (docs/decisions.md) and the references to them.

An entry keeps its number: other pages, the changelog and comments in the sources refer to it as
"decision 63", "decisions 43 to 45" or "decisions 71 and 98". The site shows the numbers as they are
written (scripts/build_site.py). GitHub counts the items of a list itself, so there the numbers are
right only if the entries stand in their order without a gap, or if a list starts anew after one. It
also takes the points of an entry for text unless they stand below its text, which begins one column
further right from number 100 on. tests/scripts/test_documents.py checks all of this.

    python scripts/decisions.py          # what is wrong with the entries of the log
    python scripts/decisions.py --sort   # puts them in order (branches append theirs side by side), and their points
"""

from __future__ import annotations

import argparse
import re
from collections.abc import Mapping, Sequence
from pathlib import Path

LOG = "docs/decisions.md"
# What starts a new list where a number is missing.
BREAK = "\n<!-- -->\n\n"
ENTRY = re.compile(r"^(\d+)\. ", re.MULTILINE)
# What stands below the text of an entry: a point, a step, a table or code.
POINT = re.compile(r"^( +)(?:- |\d+\. |\||```)", re.MULTILINE)
REFERENCE = re.compile(r"\b[Dd]ecisions?\s+\d+(?:(?:\s*[,\u2013-]|\s+and|\s+to)\s*\d+)*\b")


def entries(log: str) -> list[tuple[int, int]]:
    """The number of every entry, and the one that GitHub shows for it: the first number of a list, counted up."""
    out: list[tuple[int, int]] = []
    shown = 0
    for line in log.splitlines():
        if m := ENTRY.match(line):
            shown = shown + 1 if shown else int(m[1])
            out.append((int(m[1]), shown))
        elif line and not line.startswith(" "):
            shown = 0  # anything else at the margin ends a list
    return out


def referred(text: str) -> list[int]:
    """The numbers of the decisions that a text refers to, those within a range included."""
    out: list[int] = []
    # A link to the log needs no word: "[71 and 98](decisions.md)".
    for reference in REFERENCE.findall(re.sub(r"\[([^\]]*)\]\([^)\s]*decisions\.md\)", r"decision \1", text)):
        for m in re.finditer(r"(\d+)(?:\s*(?:[\u2013-]|to\b)\s*(\d+))?", reference):
            out += range(int(m[1]), int(m[2] or m[1]) + 1)
    return out


def split(log: str) -> tuple[str, list[str]]:
    """What stands before the entries of the log, and the text of each."""
    head, *found = re.split(r"^(?=\d+\. )", log, flags=re.MULTILINE)
    return head, found


def shallow(entry: str) -> int:
    """By how many columns the points of an entry stand left of its text."""
    text = len(entry.partition(". ")[0]) + 2
    return max(0, text - min(map(len, POINT.findall(entry)), default=text))


def problems(log: str, texts: Mapping[str, str]) -> list[str]:
    """What is wrong with the entries of the log, and with the references to it in ``texts``, given by their names."""
    own = entries(log)
    found, last = [], 0
    for number, shown in own:
        if number <= last:
            found.append(f"decision {number} stands after decision {last}")
        elif number != shown:
            found.append(
                f"GitHub shows decision {number} as {shown}: a line like {BREAK.strip()} before it starts a new list"
            )
        last = max(last, number)
    for entry in split(log)[1]:
        if columns := shallow(entry):
            number = entry.partition(".")[0]
            found.append(f"GitHub shows the points of decision {number} as text: they stand {columns} too far left")
    known = {number for number, _ in own}
    for name, text in texts.items():
        found += [f"{name}: decision {number} has no entry" for number in sorted(set(referred(text)) - known)]
    return found


def ordered(log: str) -> str:
    """The log with its entries in the order of their numbers, their points where GitHub finds them, and a new list
    after every gap."""
    head, found = split(log)
    texts = {}
    for entry in found:
        number = int(entry.partition(".")[0])
        if number in texts:
            raise ValueError(f"two decisions have the number {number}")
        first, *rest = (entry.removesuffix(BREAK).rstrip("\n") + "\n").splitlines(keepends=True)
        more = " " * shallow(entry)
        texts[number] = first + "".join(more + line if line.strip() else line for line in rest)
    out, last = head, 0
    for number in sorted(texts):
        out += ("" if number == last + 1 or not last else BREAK) + texts[number]
        last = number
    return out


def linked(reference: str, address: str, known: set[int]) -> str:
    """A reference with a link from every number that is ``known`` to its entry on the page at ``address``."""
    parts = re.split(r"(^\D*\d+|\d+)", reference)
    for i, part in enumerate(parts):
        number = re.search(r"\d+$", part)
        if i % 2 and number and int(number[0]) in known:
            parts[i] = f'<a href="{address}#decision-{int(number[0])}">{part}</a>'
    return "".join(parts)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--sort", action="store_true", help="write the log with its entries in order")
    args = parser.parse_args(argv)
    file = Path(__file__).resolve().parents[1] / LOG
    log = file.read_text(encoding="utf-8")
    if args.sort:
        log = ordered(log)
        file.write_text(log, encoding="utf-8", newline="\n")
    found = problems(log, {LOG: log})
    print("\n".join(found) or f"{len(entries(log))} decisions, each with the number that GitHub shows")
    return 1 if found else 0


if __name__ == "__main__":
    raise SystemExit(main())
