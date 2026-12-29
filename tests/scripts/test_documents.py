"""What the documents state about the repository, against the repository."""

from __future__ import annotations

import re
import sys
import unittest
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import decisions
import mutation_controls
import verify

ROOT = Path(__file__).resolve().parents[2]


def page(name: str) -> str:
    return (ROOT / name).read_text(encoding="utf-8")


def release() -> str:
    """The section of the changelog about the current release."""
    return page("CHANGELOG.md").split("\n## ")[1]


def twins(text: str) -> list[tuple[str, str]]:
    """The pairs of lines, not far from each other, that consist of nearly the same words."""
    lines = [(line.strip(), set(re.findall(r"[^\W\d_]{2,}", line.lower()))) for line in text.splitlines()]
    return [
        (one, other)
        for i, (one, words) in enumerate(lines)
        for other, others in lines[i + 1 : i + 13]
        if min(len(words), len(others)) > 4 and len(words & others) >= 0.8 * max(len(words), len(others))
    ]


class Merges(unittest.TestCase):
    def test_no_line_is_there_in_two_versions(self) -> None:
        # Every branch adds to these files, so the branches of a review are merged without conflicts (`merge=union`).
        # That keeps both versions of a line that two of them changed: the changelog had two results of one test suite.
        old, new = (
            "- The suite (`tests/a`) passes 540 of its 637 scenarios.",
            "- The suite passes 535 of its 637 scenarios.",
        )
        log = f"# Log\n\n{old}\n  More.\n{new}\n- An entry about something else.\n"
        self.assertEqual(twins(log), [(old, new)])
        for name, text in (("CHANGELOG.md", release()), (decisions.LOG, page(decisions.LOG))):
            with self.subTest(name):
                self.assertEqual(twins(text), [])


class Conformance(unittest.TestCase):
    def test_the_counts_of_the_opencypher_suite(self) -> None:
        # Its runner (crates/chronograph-core/tests/tck.rs) fails unless exactly the listed scenarios fail.
        place = "crates/chronograph-core/tests/data/tck"
        features = [file.read_text(encoding="utf-8") for file in (ROOT / place / "features").rglob("*.feature")]
        scenarios = sum(len(re.findall(r"^\s*Scenario(?: Outline)?:", text, re.MULTILINE)) for text in features)
        reasons = Counter(re.findall(r"^[^#\n]+ => ([^:\n]+):", page(f"{place}/exclusions.txt"), re.MULTILINE))
        listed = reasons.total()
        passing = scenarios - listed

        found = re.findall(r"passes\s+([\d,]+) of its ([\d,]+) scenarios and lists the ([\d,]+)", release())
        self.assertEqual(found, [(f"{passing:,}", f"{scenarios:,}", f"{listed:,}")])
        self.assertIn(f"`{place}`", release())

        section = page("docs/query.md").split("\n## Conformance\n")[1].split("\n## ")[0]
        for statement in (
            f"the {len(features)} feature files",
            f"{scenarios:,} scenarios (",
            f"{passing:,} pass. The other {listed:,} are\n",
        ):
            self.assertIn(statement, section)
        rows = [int(count) for count in re.findall(r"^\| .* \| (\d+) \|$", section, re.MULTILINE)]
        self.assertEqual(sorted(rows), sorted(reasons.values()))

        inventory = f"({scenarios:,} scenarios: {passing:,} pass, {listed:,} listed with reasons;"
        self.assertIn(inventory, page("docs/verification.md"))
        self.assertIn(f"{len(features)} files, {scenarios:,} scenarios", page(f"{place}/README.md"))


class Decisions(unittest.TestCase):
    """Pages, the changelog and comments refer to a decision by the number that is written before it."""

    def test_an_entry_has_its_number_on_github(self) -> None:
        # GitHub counts the items of a list from the number of the first; other text at the margin ends the list.
        log = "# Log\n\nNewest last.\n\n1. **One.** a\n   b\n2. **Two.** c\n    1. d\n\n    e\n{}. **Next.** f\n"
        self.assertEqual(decisions.entries(log.format(3)), [(1, 1), (2, 2), (3, 3)])
        self.assertEqual(decisions.problems(log.format(3), {}), [])
        gap = "GitHub shows decision 5 as 3: a line like <!-- --> before it starts a new list"
        self.assertEqual(decisions.problems(log.format(5), {}), [gap])
        self.assertEqual(decisions.problems(log.format("\n<!-- -->\n\n5"), {}), [])
        for number in (1, 2):
            problem = f"decision {number} stands after decision 2"
            self.assertEqual(decisions.problems(log.format(number), {}), [problem])

    def test_an_entry_has_its_points_on_github(self) -> None:
        # The text of number 100 begins one column further right than that of number 99, and so must its points.
        points = "    - b\n      c\n\n      ```\n      d\n      ```\n"
        deeper = "     - b\n       c\n\n       ```\n       d\n       ```\n"
        for first, second, right in (("99", points, True), ("100", points, False), ("100", deeper, True)):
            with self.subTest(first, right=right):
                log = f"# Log\n\n{first}. **A.** a\n    goes on.\n{second}"
                wrong = [f"GitHub shows the points of decision {first} as text: they stand 1 too far left"]
                self.assertEqual(decisions.problems(log, {}), [] if right else wrong)
                in_order = decisions.ordered(log)
                self.assertEqual(decisions.problems(in_order, {}), [])
                self.assertEqual(in_order == log, right)
                self.assertTrue(in_order.endswith(second if right else deeper))

    def test_a_reference_needs_its_entry(self) -> None:
        log = "".join(f"{number}. **A.** b\n" for number in range(1, 13))
        for text, numbers in {
            "(decision 7)": [7],
            "[decision\n  8](docs/decisions.md); #9": [8],
            "[decisions 1, 12](decisions.md)): 3 parsers": [1, 12],
            "decisions 4\u20136 do not, 8 do": [4, 5, 6],
            "Decisions 9-10 and 2 to 3": [9, 10, 2, 3],
            "Decisions:\n[10 and 11](decisions.md)": [10, 11],
            "the [decision log](docs/decisions.md), a decision of 7 people": [],
        }.items():
            with self.subTest(text):
                self.assertEqual(decisions.referred(text), numbers)
                self.assertEqual(decisions.problems(log, {"page": text}), [])
        lost = ["page: decision 13 has no entry", "page: decision 14 has no entry"]
        self.assertEqual(decisions.problems(log, {"page": "decisions 12\u201314, and again decision 14"}), lost)

    def test_the_entries_can_be_put_in_order(self) -> None:
        one, two, five, six = (
            "1. **One.** a\n",
            "2. **Two.** b\n    1. c\n\n    d\n",
            "5. **Five.** e\n",
            "6. **Six.** f\n",
        )
        right = f"# Log\n\nText.\n\n{one}{two}\n<!-- -->\n\n{five}{six}"
        self.assertEqual(decisions.problems(right, {}), [])
        for log in (right, f"# Log\n\nText.\n\n{one}{six}{two}{five}", f"# Log\n\nText.\n\n{five}\n{six}{two}\n{one}"):
            self.assertEqual(decisions.ordered(log), right)
        with self.assertRaisesRegex(ValueError, "two decisions have the number 5"):
            decisions.ordered(right + five)
        # Nothing of the real log is lost, and the site shows the same entries.
        log = page(decisions.LOG)
        after = decisions.ordered(log)
        self.assertEqual(
            [number for number, _ in decisions.entries(after)], sorted(n for n, _ in decisions.entries(log))
        )
        self.assertEqual(sorted(after.replace("<!-- -->", "").split()), sorted(log.replace("<!-- -->", "").split()))
        self.assertEqual(decisions.problems(after, {}), [])

    def test_every_entry_is_found_by_its_number(self) -> None:
        pages = [*verify.markdown_pages(), *ROOT.glob("crates/*/src/**/*.rs"), *ROOT.glob("crates/*/tests/*.rs")]
        pages += [*ROOT.glob("scripts/*.py"), *ROOT.glob("tests/python/*.py"), *ROOT.glob(".github/workflows/*.yml")]
        texts = {file.relative_to(ROOT).as_posix(): file.read_text(encoding="utf-8") for file in pages}
        self.assertEqual(decisions.problems(page(decisions.LOG), texts), [])


def wrong_totals(total: int, guide: str, changes: str) -> list[str]:
    """The statements about the number of mutation controls that are not right. Before 0.5 there were 52."""
    stated = {
        "the test inventory": (re.findall(r"(\d+) deliberate mutants", guide), [str(total)]),
        "the changelog": (
            re.findall(r"(\d+) new mutation controls \((\d+) in all\)", changes),
            [(str(total - 52), str(total))],
        ),
    }
    return [f"{where} says {found}, not {right}" for where, (found, right) in stated.items() if found != right]


class Wrapper(unittest.TestCase):
    def test_the_shorthands_have_the_parameters_of_the_wrapper(self) -> None:
        source = page("site/playground/chronograph.js").split("export class Chronograph {")[1].split("\n}\n")[0]
        methods = {
            name: parameters.count(",") + 1 if parameters else 0
            for name, parameters in re.findall(r"^  (\w+)\((.*)\) \{$", source, re.MULTILINE)
            if name not in ("constructor", "call")
        }
        text = page("docs/wasm.md").split("\nShorthands: ")[1].split("\n`memoryBytes`")[0]
        documented = {
            name: parameters.count(",") + 1 if parameters else 0
            for name, parameters in re.findall(r"`(\w+)\(([^`]*)\)`", text)
        }
        self.assertIn("release", methods)
        self.assertEqual(documented, methods)


class Controls(unittest.TestCase):
    def test_a_wrong_or_missing_total_is_found(self) -> None:
        guide, changes = "60 deliberate mutants, each", "- 8 new mutation controls (60 in all), each"
        self.assertEqual(wrong_totals(60, guide, changes), [])
        old = "the test inventory says ['60'], not ['61']"
        self.assertEqual(wrong_totals(61, guide, changes)[0], old)
        self.assertEqual(wrong_totals(60, guide, ""), ["the changelog says [], not [('8', '60')]"])
        self.assertEqual(len(wrong_totals(60, guide * 2, changes.replace("8", "9"))), 2)

    def test_the_documents_have_the_number_of_the_controls(self) -> None:
        total = len(mutation_controls.MUTATIONS)
        self.assertEqual(wrong_totals(total, page("docs/verification.md"), release()), [])


if __name__ == "__main__":
    unittest.main()
