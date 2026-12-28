"""Self-tests of scripts/rust_bodies.py: the braces of a function are found whatever else has braces."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from rust_bodies import function_bodies

ROOT = Path(__file__).resolve().parents[2]


def bodies(text: str) -> list[str]:
    return [text[body.start : body.end] for body in function_bodies(text)]


class Bodies(unittest.TestCase):
    def test_braces_in_texts_and_comments_do_not_count(self) -> None:
        for inside in (
            '"}"',
            r'"\"}"',
            r'"\\"',
            'r"\\"',
            'r#"}"}"#',
            'br##"}"#}"##',
            "'}'",
            r"'\''",
            r"'\u{7D}'",
            "b'{'",
            "'a: loop { break 'a; }",
            "/* } /* } */ } */",
            "// }\n",
            "r#type",
            "{ { } }",
            "|x| { x }",
        ):
            with self.subTest(inside):
                body = f"{{ {inside} }}"
                self.assertEqual(bodies(f"fn f() {body}\nfn g() {{}}"), [body, "{}"])

    def test_the_body_comes_after_the_whole_signature(self) -> None:
        for signature in (
            "fn f<'a, T: Fn(&'a str) -> u8>(x: T) -> [u8; 2] where T: Copy",
            "pub(crate) async unsafe fn f(g: fn(u8) -> u8)",
            'extern "C" fn f()',
            "fn $name($x: $t)",
        ):
            with self.subTest(signature):
                self.assertEqual(bodies(f"impl X {{ {signature} {{ 1 }} }}"), ["{ 1 }"])

    def test_only_functions_have_bodies(self) -> None:
        text = """
struct S { f: fn(u8) -> u8 }
trait T { fn declared(&self) -> [u8; 3]; const X: u8 = { 1 }; fn default(&self) { 2 } }
static G: fn(u8) -> u8 = { h };
macro_rules! m { ($x:expr) => { { $x } } }
"""
        self.assertEqual(bodies(text), ["{ 2 }"])

    def test_a_function_within_a_function_is_part_of_it(self) -> None:
        self.assertEqual(bodies("fn f() { fn g() { 1 } g() } fn h() { 2 }"), ["{ fn g() { 1 } g() }", "{ 2 }"])

    def test_a_const_function_is_marked(self) -> None:
        text = "const fn a() {} pub const unsafe fn b() {} fn c() {} const X: u8 = 1; fn d() {} const { fn e() {} }"
        self.assertEqual([body.const for body in function_bodies(text)], [True, True, False, False, False])

    def test_a_source_that_does_not_close_is_an_error(self) -> None:
        for text in ("fn f() {", "fn f() { ( }", "/* /* */", 'fn f() { "', 'r#"'):
            with self.subTest(text), self.assertRaises(ValueError):
                function_bodies(text)

    def test_every_source_of_the_repository_can_be_read(self) -> None:
        for path in (ROOT / "crates").rglob("src/**/*.rs"):
            with self.subTest(path.name):
                text = path.read_text(encoding="utf-8")
                for body in function_bodies(text):
                    self.assertEqual(text[body.start] + text[body.end - 1], "{}")


if __name__ == "__main__":
    unittest.main()
