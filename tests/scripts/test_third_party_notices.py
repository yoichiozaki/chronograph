"""Self-tests of scripts/third_party_notices.py: the notices name every third-party suite that the
repository vendors, and a suite without an entry stops the generator."""

from __future__ import annotations

import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import third_party_notices as notices


class Networkx(unittest.TestCase):
    def test_its_notice_is_in_the_file_and_in_the_code_that_follows_it(self) -> None:
        self.assertIn(notices.networkx_section(), notices.OUT.read_text(encoding="utf-8"))
        code = notices.ROOT / "crates/chronograph-core/src/algorithms/ordered/mod.rs"
        quoted = "".join(f"// {line}".rstrip() + "\n" for line in notices.NETWORKX_NOTICE.splitlines())
        self.assertIn(quoted, code.read_text(encoding="utf-8"))


class TestData(unittest.TestCase):
    def test_every_vendored_suite_has_its_license_or_notice_in_the_file(self) -> None:
        text = (notices.ROOT / "THIRD-PARTY-NOTICES.txt").read_text(encoding="utf-8")
        suites = [path for path in notices.SUITES.iterdir() if path.is_dir()]
        self.assertGreater(len(suites), 3)
        for suite in suites:
            with self.subTest(suite.name):
                kept = [path for name in ("NOTICE", "LICENSE.md") if (path := suite / name).is_file()]
                self.assertTrue(f"File: {kept[0].relative_to(notices.ROOT).as_posix()}\n" in text, "not listed")
                self.assertTrue(kept[0].read_text(encoding="utf-8").strip() in text, "not quoted")

    def test_a_suite_without_an_entry_and_an_entry_without_a_suite_stop_the_run(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            suites = root / notices.SUITES.relative_to(notices.ROOT)
            for *_, path in notices.TEST_DATA:
                (root / path).parent.mkdir(parents=True)
                for file in (notices.ROOT / path).parent.glob("[LN][IO]*"):
                    shutil.copy(file, (root / path).parent)
            for name in ("LICENSE-MIT", "LICENSE-APACHE"):
                shutil.copy(notices.ROOT / name, root)
            with mock.patch.object(notices, "ROOT", root), mock.patch.object(notices, "SUITES", suites):
                notices.render([])
                (suites / "another").mkdir()
                with self.assertRaisesRegex(SystemExit, "differ: another"):
                    notices.render([])
                (suites / "another").rmdir()
                # The entry says that the license of the TCK is the text of LICENSE-APACHE.
                (suites / "tck" / "LICENSE").write_text("Another license\n", encoding="utf-8")
                with self.assertRaisesRegex(SystemExit, "not the text of LICENSE-APACHE"):
                    notices.render([])
                shutil.rmtree(suites / "tck")
                with self.assertRaisesRegex(SystemExit, "differ: tck"):
                    notices.render([])


if __name__ == "__main__":
    unittest.main()
