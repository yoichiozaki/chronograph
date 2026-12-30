"""Graphs in files: ``python -m chronograph text``, ``diff`` and ``merge``, and what Git does with them."""

from __future__ import annotations

import contextlib
import io
import json
import os
import random
import re
import shlex
import subprocess
import sys
import tempfile
import unittest
import xml.dom.minidom
from pathlib import Path
from unittest import mock

import chronograph as cg
from chronograph import __main__, _files, _layout, rdf, shacl

HEAD = "@prefix ex: <http://ex/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n"
ZOO = f"""# The animals of the zoo.
{HEAD}
# Big cats
ex:leo a ex:Lion ;
    ex:age 7 ;   # since spring
    ex:livesIn ex:savanna .

ex:tina a ex:Tiger ;
    ex:age 4 .

ex:savanna a ex:Enclosure .
"""


# An ontology as editors for ontologies write it.
OWL = """<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE rdf:RDF [ <!ENTITY zoo "http://zoo/" > ]>
<rdf:RDF xmlns="&zoo;" xmlns:zoo="&zoo;" xmlns:owl="http://www.w3.org/2002/07/owl#"
         xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#">

    <!-- Cats -->
    <owl:Class rdf:about="&zoo;Lion">
        <rdfs:subClassOf rdf:resource="&zoo;Cat"/>
        <rdfs:label>lion</rdfs:label>
    </owl:Class>

    <!-- Others -->
    <owl:Class rdf:about="&zoo;Bear">
        <rdfs:label>bear</rdfs:label>
    </owl:Class>
</rdf:RDF>
"""


def run(*args: str | Path, status: int = 0, cwd: Path | None = None) -> tuple[str, str]:
    """The output and the messages of ``python -m chronograph``."""
    command = [sys.executable, "-m", "chronograph", *map(str, args)]
    done = subprocess.run(command, capture_output=True, cwd=cwd, encoding="utf-8", env=dict(os.environ, PYTHONUTF8="1"))
    if done.returncode != status:
        raise AssertionError(f"status {done.returncode}, not {status}: {done.stdout}\n{done.stderr}")
    return done.stdout, done.stderr


def document(text: str, format: str = "turtle", encoding: str = "utf-8") -> _layout.Document:
    return _layout.Document("zoo", text.encode(encoding), format)


def merged(ours: str, base: str, theirs: str, **options: object) -> tuple[str, list[str]]:
    data, conflicts = _files.merge(*map(document, (ours, base, theirs)), **options)  # type: ignore[arg-type]
    return data.decode(), conflicts


class Files(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)

    def write(self, name: str, content: str | bytes) -> Path:
        path = self.directory / name
        path.write_bytes(content.encode() if isinstance(content, str) else content)
        return path

    def test_equal_graphs_have_equal_lines(self) -> None:
        zoo = self.write("zoo.ttl", ZOO)
        expected = [
            'ex:leo ex:age "7"^^xsd:integer .',
            "ex:leo ex:livesIn ex:savanna .",
            "ex:leo rdf:type ex:Lion .",
            "ex:savanna rdf:type ex:Enclosure .",
            'ex:tina ex:age "4"^^xsd:integer .',
            "ex:tina rdf:type ex:Tiger .",
        ]
        self.assertEqual(run("text", "--compact", zoo)[0].splitlines(), expected)
        # Without that, the lines do not depend on the prefixes that a file declares.
        full = [re.sub(r"ex:(\w+)", r"<http://ex/\1>", line) for line in expected]
        again = self.write("again.nt", rdf.serialize(rdf.parse(zoo), "ntriples"))
        renamed = self.write("renamed.ttl", ZOO.replace("ex:", "zoo:"))
        for file in (zoo, again, renamed):
            self.assertEqual(run("text", file), ("\n".join([*full, ""]), ""))
            self.assertEqual(run("diff", zoo, file), ("", ""))

    def test_a_diff_has_the_statements_that_changed(self) -> None:
        old = self.write("old.ttl", ZOO)
        new = self.write(
            "new.ttl", ZOO.replace("ex:age 7", "ex:age 8").replace("ex:tina a ex:Tiger ;\n    ex:age 4 .", "")
        )
        changes, _ = run("diff", old, new, status=1)
        self.assertEqual(
            changes.splitlines(),
            [
                '- ex:leo ex:age "7"^^xsd:integer .',
                '+ ex:leo ex:age "8"^^xsd:integer .',
                '- ex:tina ex:age "4"^^xsd:integer .',
                "- ex:tina rdf:type ex:Tiger .",
            ],
        )
        _, message = run("diff", old, self.write("broken.ttl", "ex:a"), status=2)
        self.assertIn("broken.ttl: RDF syntax error at line 1", message)
        _, message = run("diff", old, self.write("zoo.txt", ZOO), status=2)
        self.assertIn("cannot tell the format of", message)
        self.assertEqual(run("diff", "--format", "turtle", old, self.directory / "zoo.txt")[0], "")

    def test_snapshot_files(self) -> None:
        g = cg.Graph(directed=True)
        g.add_node("shop", {"price": 10, "名": "店"})
        g.add_nodes(["depot", "kiosk"])
        g.add_edge("depot", "shop", 5, {"road": "A1"})
        base = g.commit("base")
        left, right = base.branch(), base.branch()
        left.set_node_attr("shop", "price", 12)
        left.set_weight("depot", "shop", 6)
        right.set_node_attr("shop", "price", 9)
        right.remove_node("kiosk")
        files = [
            self.write(name, s.to_bytes())
            for name, s in (("ours", left.commit("left")), ("base", base), ("theirs", right.commit("right")))
        ]
        self.assertEqual(
            run("text", files[1])[0].splitlines(),
            [
                "directed graph",
                'node "depot"',
                'node "kiosk"',
                'node "shop" {"price": 10, "名": "店"}',
                'edge "depot" -> "shop" 5 {"road": "A1"}',
            ],
        )
        changes, _ = run("diff", files[1], files[2], status=1)
        self.assertEqual(
            changes.splitlines(),
            ['- node "kiosk"', '- node "shop" {"price": 10, "名": "店"}', '+ node "shop" {"price": 9, "名": "店"}'],
        )
        _, message = run("merge", *files, status=1)
        self.assertIn("node 'shop': attribute 'price' 10 has become 12 in ours and 9 in theirs", message)
        result = cg.load(files[0])
        self.assertEqual((result.node_attr("shop", "price"), result.weight("depot", "shop")), (12, 6))
        self.assertEqual((result.has_node("kiosk"), result.message), (False, "left"))
        run("merge", "--theirs", *files)
        self.assertEqual(cg.load(files[0]).node_attr("shop", "price"), 9)
        _, message = run("merge", "--union", *files, status=129)
        self.assertIn("--union is for RDF", message)

    def test_rdf_snapshot_nodes_follow_the_merged_triples(self) -> None:
        one, two, new = "ex:a ex:p ex:b .\n", "ex:a ex:p ex:c .\n", "ex:b ex:q ex:c .\n"
        for ours, base, theirs in (("", one, one + new), (one, one + two, two)):
            with self.subTest(base=base):
                versions = [HEAD + text for text in (ours, base, theirs)]
                turtle, conflicts = merged(*versions)
                self.assertEqual(conflicts, [])
                files = [
                    self.write(f"{n}.chrono", rdf.parse(text, "turtle").to_bytes()) for n, text in enumerate(versions)
                ]
                run("merge", *files)
                result = rdf.serialize(cg.load(files[0]), "turtle")
                expected = set(rdf.triples(rdf.parse(turtle, "turtle")))
                self.assertEqual(set(rdf.triples(rdf.parse(result, "turtle"))), expected)

    def test_a_merged_snapshot_file_keeps_message_and_timestamp(self) -> None:
        def version(message: str, timestamp: int | None, *nodes: str) -> bytes:
            g = cg.Graph()
            g.add_nodes(nodes)
            return g.commit(message, timestamp=timestamp).to_bytes()

        base = version("base", 100, "a")
        for name, ours, other in (
            ("theirs is the base", version("ours", 200, "a", "b"), base),
            ("ours is the base", base, version("theirs", 200, "a", "c")),
            ("both changed", version("ours", 200, "a", "b"), version("theirs", 300, "a", "c")),
            ("before the base, as in a rebase", version("ours", 50, "a", "b"), version("theirs", 60, "a", "c")),
            ("no timestamp", version("ours", None, "a", "b"), version("theirs", 200, "a", "c")),
        ):
            for before in (base, b""):
                with self.subTest(name, empty=not before):
                    files = [self.write(*file) for file in (("ours", ours), ("base", before), ("theirs", other))]
                    run("merge", *files)
                    result, mine, new = cg.load(files[0]), cg.Snapshot.from_bytes(ours), cg.Snapshot.from_bytes(other)
                    self.assertEqual((result.message, result.timestamp), (mine.message, mine.timestamp))
                    self.assertEqual(set(result.nodes()), {*mine.nodes(), *new.nodes()})

    def test_a_merge_with_an_empty_base(self) -> None:
        """What Git gives for a file that both sides have added."""
        g = cg.Graph(directed=False)
        g.add_node("a")
        one = self.write("one", g.commit("one").to_bytes())
        g.add_node("b")
        other = self.write("other", g.commit("other").to_bytes())
        run("merge", one, self.write("empty", ""), other)
        self.assertEqual(cg.load(one).nodes(), ["a", "b"])
        self.assertEqual(
            rdf.triples(rdf.parse(merged(ZOO, "", HEAD + "ex:a ex:p ex:b .\n")[0], "turtle"))[0].object, "http://ex/b"
        )

    def test_edits_of_different_statements_keep_the_text_of_both(self) -> None:
        ours = ZOO.replace("ex:age 4 .", "ex:age 5 .")
        theirs = ZOO.replace("# Big cats", "# Lions first").replace("ex:savanna a", "ex:savanna ex:size 3 ; a")
        text, conflicts = merged(ours, ZOO, theirs)
        self.assertEqual(conflicts, [])
        self.assertEqual(text, theirs.replace("ex:age 4 .", "ex:age 5 ."))

    def test_a_comment_that_one_side_has_changed_stays(self) -> None:
        """Although the graph of the other side is the merge."""
        commented = ZOO.replace("# Big cats", "# Lions first").replace("ex:age 4 .", "ex:age 4 .  # in May")
        for text in (commented, commented.replace("ex:savanna a", "# A new one.\nex:savanna a")):
            other = ZOO.replace("ex:age 7", "ex:age 8")
            expected = text.replace("ex:age 7", "ex:age 8")
            self.assertEqual(merged(text, ZOO, other), (expected, []))
            self.assertEqual(merged(other, ZOO, text), (expected, []))

    def test_only_cr_and_lf_end_a_turtle_comment(self) -> None:
        base = HEAD + "ex:a ex:p 1 .\nex:b ex:p 1 .\n"
        ours = HEAD + "# mine\nex:a ex:p 2 .\n# mine too\nex:b ex:p 1 .\n"
        for char in "\f\v\x1c\x1d\x1e\x85\u2028\u2029":
            with self.subTest(char=char):
                comment = f"# See{char}chapter 3\nex:b"
                theirs = base.replace("ex:b", comment)
                self.assertEqual(merged(ours, base, theirs), (ours.replace("ex:b", comment), []))

    def test_two_statements_added_at_one_place(self) -> None:
        """Where lines are in conflict and nothing is wrong."""
        ours, theirs = (f"{ZOO}\n# {name}\nex:{name} a ex:Bear .\n" for name in ("anna", "bert"))
        text, conflicts = merged(ours, ZOO, theirs)
        self.assertEqual(conflicts, [])
        self.assertEqual(text, f"{ours}\n# bert\nex:bert a ex:Bear .\n")

    def test_a_statement_that_both_have_changed_is_written_anew(self) -> None:
        ours = ZOO.replace("ex:age 7 ;", "ex:age 8 ;")
        theirs = ZOO.replace("ex:livesIn ex:savanna .", 'ex:livesIn ex:savanna ; ex:born "2019-05-01"^^xsd:date .')
        text, conflicts = merged(ours, ZOO, theirs)
        self.assertEqual(conflicts, [])
        head, _, rest = text.partition("# Big cats\n")
        self.assertEqual(head, ZOO.partition("# Big cats\n")[0])
        self.assertTrue(rest.startswith("ex:leo a ex:Lion ;\n    ex:age 8 ;\n    ex:born"))
        self.assertTrue(rest.endswith(ZOO.partition("ex:savanna .\n")[2]))

    def test_only_the_statements_that_both_have_changed_lose_their_comments(self) -> None:
        zoo = """@prefix : <http://e/> .

# Who looks after the zoo.
:zoo :keeper :ann .   # since 2020

# The animals.
:animals {
  # He came from Leipzig.
  :leo :age 7 .
  :tina :age 3 .
}
"""
        ours, theirs = (zoo.replace("3 .\n", f"3 .\n  :{name} :age 4 .\n") for name in ("max", "mia"))
        both = zoo.replace("3 .\n", "3 .\n  :max :age 4 .\n  :mia :age 4 .\n")
        data, conflicts = _files.merge(*(document(text, "trig") for text in (ours, zoo, theirs)))
        self.assertEqual((data.decode(), conflicts), (both, []))
        leo = """@prefix : <http://e/> .
# The keeper.
:zoo :keeper :ann .
# His age.
:leo :age 7 .  # in May
# More.
:leo :name "Leo" ; :likes :tina .
"""
        text, conflicts = merged(leo.replace('"Leo"', '"Leopold"'), leo, leo.replace(":tina", ":max"))
        self.assertEqual(conflicts, [])
        start = leo.partition(":leo :name")[0]
        self.assertEqual(text[: len(start)], start)
        expected = leo.replace('"Leo"', '"Leopold"').replace(":tina", ":max")
        self.assertEqual(rdf.canonicalize(text, "turtle"), rdf.canonicalize(expected, "turtle"))

    def test_a_file_that_is_written_anew_is_reported(self) -> None:
        # Both sides have changed one line, and JSON has no statements to merge.
        base = '{"@id": "http://ex/leo", "http://ex/age": 7, "http://ex/name": "Leo"}\n'
        files = [
            self.write(name, text)
            for name, text in (
                ("a.jsonld", base.replace("7", "8")),
                ("o.jsonld", base),
                ("b.jsonld", base.replace("Leo", "Max")),
            )
        ]
        self.assertEqual(run("merge", *files), ("", f"{files[0]}: written anew: comments and layout are lost\n"))
        self.assertEqual(run("merge", files[0], files[1], files[1])[1], "")

    def test_line_ends_and_the_byte_order_mark_stay(self) -> None:
        def three(*texts: str) -> tuple[bytes, list[str]]:
            return _files.merge(*map(document, texts))

        base = '\ufeff@prefix : <http://e/> .\r\n:a :p "old" .\r\n:b :p 1 .\r\n'
        ours, theirs = base.replace("old", "one"), base.replace("old", "two")
        data, conflicts = three(ours, base, theirs)
        self.assertEqual(data, f"\ufeff# CONFLICT {conflicts[0]}\r\n{ours[1:]}".encode())
        self.assertEqual(three(ours, base, base), (ours.encode(), []))
        self.assertEqual(three(base, base, ours), (ours.encode(), []))
        # What is written anew has the line ends of the file, too.
        data, _ = three(base.replace('"old"', '"old" ; :q 1'), base, base.replace('"old"', '"old" ; :r 1'))
        self.assertEqual((data.count(b"\n"), data[:3]), (data.count(b"\r\n"), b"\xef\xbb\xbf"))
        # Another editor has changed all line ends on the other side.
        self.assertEqual(
            three(ours, base, base.replace("\r\n", "\n") + ":c :p 1 .\n")[0], (ours + ":c :p 1 .\r\n").encode()
        )

    def test_prefixes_that_are_relative_to_the_base(self) -> None:
        base = "@base <http://e/zoo> .\n@prefix : <#> .\n# Cats\n:leo :age 7 ; :near :max .\n"
        text, conflicts = merged(base.replace("7", "8"), base, base.replace(":max", ":tina"))
        self.assertEqual(conflicts, [])
        self.assertTrue(text.startswith(base.partition(":leo")[0]))
        self.assertNotIn("<http://e/zoo#", text)
        lines, _ = run("text", "--compact", self.write("zoo.ttl", base))
        self.assertEqual(lines, ':leo :age "7"^^xsd:integer .\n:leo :near :max .\n')

    def test_a_value_that_both_have_replaced(self) -> None:
        ours, theirs = ZOO.replace("ex:age 7", "ex:age 8"), ZOO.replace("ex:age 7", "ex:age 9")
        text, conflicts = merged(ours, ZOO, theirs)
        line = 'ex:leo ex:age: "7"^^xsd:integer has become "8"^^xsd:integer in ours and "9"^^xsd:integer in theirs'
        self.assertEqual((conflicts, text), ([line], f"# CONFLICT {line}\n{ours}"))
        self.assertEqual(merged(ours, ZOO, theirs, favor="ours"), (ours, []))
        self.assertEqual(merged(ours, ZOO, theirs, favor="theirs"), (theirs, []))
        both, conflicts = merged(ours, ZOO, theirs, favor="union")
        self.assertEqual(conflicts, [])
        ages = {t.object for t in rdf.triples(rdf.parse(both, "turtle")) if t[:2] == ("http://ex/leo", "http://ex/age")}
        self.assertEqual({rdf.value(age) for age in ages}, {8, 9})
        # Removed by one side and replaced by the other one: nothing is there twice.
        older = ZOO.replace("ex:age 4", "ex:age 5")
        self.assertEqual(merged(older, ZOO, ZOO.replace(";\n    ex:age 4", "")), (older, []))

    def test_a_property_with_several_values(self) -> None:
        """A value that both sides have removed is not replaced by one that only one of them has added."""

        def tags(*tags: str) -> str:
            return HEAD + f"ex:leo ex:tag {', '.join(map('ex:{}'.format, tags))} .\n"

        for ours, theirs, expected in (
            (tags("keep"), tags("keep2"), {"keep2"}),
            (tags("keep", "new"), tags("keep"), {"keep", "new"}),
            (tags("keep", "new"), tags("old"), {"new"}),
        ):
            for one, other in ((ours, theirs), (theirs, ours)):
                for favor in (None, "ours", "theirs"):
                    text, conflicts = merged(one, tags("old", "keep"), other, favor=favor)
                    found = {t.object.rpartition("/")[2] for t in rdf.triples(rdf.parse(text, "turtle"))}
                    self.assertEqual((found, conflicts), (expected, []), (one, other, favor))

    def test_blank_nodes_go_with_what_has_led_to_them(self) -> None:
        shape = HEAD + "ex:S ex:property [ ex:path ex:name ; ex:min {} ] .\nex:T ex:p ex:o .\n"
        ours, base, theirs = (shape.format(n) for n in (2, 1, 3))
        for favor, text in (("ours", ours), ("theirs", theirs)):
            self.assertEqual(merged(ours, base, theirs, favor=favor), (text, []))
        _, conflicts = merged(ours, base, theirs)
        self.assertEqual(len(conflicts), 1)
        # One that has been there by itself stays, whoever has led to it since.
        alone = HEAD + '_:b ex:name "Shared" .\nex:s ex:p {} .\n'
        ours, base, theirs = (alone.format(value) for value in ("ex:mine", "ex:old", "_:b"))
        self.assertEqual(merged(ours, base, theirs, favor="ours"), (ours, []))
        self.assertEqual(merged(theirs, base, ours, favor="theirs"), (ours, []))
        self.assertEqual(merged(ours, base, theirs, favor="theirs"), (theirs, []))

    def test_annotations_go_with_their_triple_in_its_graph(self) -> None:
        text = HEAD + 'ex:g {{ ex:s ex:p {} . }}\nex:h {{ ex:s ex:p ex:b {{| ex:source "h" |}} . }}\n'
        ours, base, theirs = (text.format(value) for value in ("ex:a", "ex:old", 'ex:b {| ex:source "g" |}'))
        for favor, expected in (("ours", ours), ("theirs", theirs)):
            data, conflicts = _files.merge(
                *(document(text, "trig") for text in (ours, base, theirs)),
                favor=favor,  # type: ignore[arg-type]
            )
            self.assertEqual((data.decode(), conflicts), (expected, []))

    def test_a_statement_is_read_with_the_prefixes_of_its_side(self) -> None:
        base = ZOO + "\n# Bears\nex:anna ex:age 3 .\n"
        born = base.replace("@prefix xsd:", "@prefix zoo: <http://zoo/> .\n@prefix xsd:")
        born = born.replace("ex:anna ex:age 3", "ex:anna ex:age 3 ; zoo:born 2023")
        text, conflicts = merged(ZOO, base, born)
        self.assertEqual(conflicts, [])
        self.assertIn("# The animals of the zoo.\n", text)
        self.assertIn(ZOO.partition("# Big cats\n")[2], text)
        self.assertIn("# Bears\nex:anna zoo:born 2023 .\n", text)

    def test_names_that_turtle_does_not_allow_are_no_prefixes(self) -> None:
        vocabulary = '{"@context": {"@vocab": "http://ex/", "1": "http://one/"}, "@id": "http://ex/leo", "age": 4}'
        lines, _ = run("text", self.write("zoo.jsonld", vocabulary))
        self.assertEqual(lines, '<http://ex/leo> <http://ex/age> "4"^^xsd:integer .\n')
        lines, _ = run(
            "text", self.write("zoo.owl", OWL.replace("xmlns:zoo=", "xmlns:_zoo=").replace(' xmlns="&zoo;"', ""))
        )
        self.assertIn("<http://zoo/Bear> rdf:type owl:Class .\n", lines)

    def test_shapes_say_what_is_wrong_with_a_merge(self) -> None:
        shapes = shacl.Shapes(
            """@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex/> .
            ex:Animal sh:targetClass ex:Lion, ex:Tiger ;
                sh:property [ sh:path ex:livesIn ; sh:maxCount 1 ; sh:message "an animal lives in one place" ] ."""
        )
        ours = ZOO.replace("ex:age 4 .", "ex:age 4 ; ex:livesIn ex:savanna .")
        theirs = ZOO.replace("ex:age 4 .", "ex:age 4 ; ex:livesIn ex:jungle .")
        self.assertEqual(merged(ours, ZOO, theirs)[1], [])
        text, conflicts = merged(ours, ZOO, theirs, shapes=shapes)
        [conflict] = conflicts
        self.assertTrue(conflict.startswith("ex:tina ex:livesIn: an animal lives in one place (shape "), conflict)
        self.assertTrue(text.startswith(f"# CONFLICT {conflict}\n"))
        # What was wrong before is not the fault of the merge.
        wrong = ours.replace(
            "ex:livesIn ex:savanna .\n\nex:savanna", "ex:livesIn ex:savanna, ex:jungle .\n\nex:savanna"
        )
        self.assertEqual(merged(wrong, wrong, ours, shapes=shapes)[1], [])

        # The same shapes in JSON-LD, whose context is somewhere else, and for snapshot files.
        files = [self.write(f"{n}.ttl", text) for n, text in enumerate((ours, ZOO, theirs))]
        turtle = self.write(
            "shapes.ttl",
            """@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex/> .
            ex:Animal sh:targetClass ex:Tiger ; sh:property ex:Home . ex:Home sh:path ex:livesIn ; sh:maxCount 1 .""",
        )
        terms = {
            "@vocab": shacl.SH,
            **{name: {"@type": "@id"} for name in ("targetClass", "property", "path")},
        }
        named = {
            "@context": "http://ex/shapes",
            "@id": "http://ex/Animal",
            "targetClass": "http://ex/Tiger",
            "property": {"@id": "http://ex/Home", "path": "http://ex/livesIn", "maxCount": 1},
        }
        there = f"http://ex/shapes={self.write('terms.json', json.dumps({'@context': terms}))}"
        json_ld = self.write("shapes.jsonld", json.dumps(named))
        text, message = run("merge", "-p", "--shapes", turtle, *files, status=1)
        self.assertIn("ex:tina ex:livesIn: MaxCount (shape ex:Home)", message)
        self.assertEqual(
            run("merge", "-p", "--shapes", json_ld, "--contexts", there, *files, status=1), (text, message)
        )
        _, failure = run("merge", "-p", "--shapes", json_ld, *files, status=129)
        self.assertIn("loading remote context failed", failure)

        # And if other shapes import them.
        importing = self.write(
            "all.ttl", "<http://ex/all> <http://www.w3.org/2002/07/owl#imports> <http://ex/zoo=1>, <http://ex/more> ."
        )
        _, warning = run("merge", "-p", "--shapes", importing, *files)
        for iri in ("http://ex/more", "http://ex/zoo=1"):
            self.assertIn(f"all.ttl: validating without its import {iri}: give --shapes-import {iri}=FILE\n", warning)
        imports = ["--shapes-import", f"http://ex/more={turtle}"]
        self.assertIn(
            "ex:tina ex:livesIn: MaxCount",
            run("merge", "-p", "--shapes", importing, *imports, *files, status=1)[1],
        )
        imports = ["--shapes-import", f"http://ex/zoo=1={json_ld}", "--shapes-import", f"http://ex/more={turtle}"]
        text, message = run("merge", "-p", "--shapes", importing, *imports, "--contexts", there, *files, status=1)
        self.assertNotIn("without its import", message)
        self.assertEqual(message.count("MaxCount"), 1)
        for options, why in (
            (["--shapes-import", f"http://ex/more={turtle}"], "--shapes-import is for the shapes of --shapes"),
            (["--shapes", importing, "--shapes-import", "x"], "--shapes-import takes IRI=FILE, not 'x'"),
            (["--shapes", importing, *imports, *imports[:2]], "--shapes-import has http://ex/zoo=1 twice"),
        ):
            self.assertIn(why, run("merge", "-p", *options, *files, status=129)[1])

    def test_shapes_check_the_merge_of_snapshot_files_that_hold_rdf(self) -> None:
        """What they find is what they find in the same graphs as Turtle."""
        shapes = self.write(
            "shapes.ttl",
            """@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex/> .
            ex:Animal sh:targetClass ex:Tiger ; sh:property ex:Home . ex:Home sh:path ex:livesIn ; sh:maxCount 1 .""",
        )
        rng, statuses = random.Random(849), set()
        base = HEAD + "".join(f"ex:t{n} a ex:Tiger .\n" for n in range(3))
        for _ in range(8):
            homes = [
                "".join(f"ex:t{n} ex:livesIn ex:{rng.choice('ab')} .\n" for n in range(3) if rng.random() < 0.6)
                for _ in range(2)
            ]
            versions = [base + homes[0], base, base + homes[1]]
            turtle = [self.write(f"{n}.ttl", text) for n, text in enumerate(versions)]
            files = [self.write(f"{n}.chrono", rdf.parse(text, "turtle").to_bytes()) for n, text in enumerate(versions)]
            options = ["-p", "--shapes", str(shapes), *map(str, turtle)]
            with (
                contextlib.redirect_stderr(io.StringIO()) as expected,
                mock.patch.object(__main__, "_print"),
            ):
                status = __main__.main(["merge", *options])
            statuses.add(status)
            _, message = run("merge", "--shapes", shapes, *files, status=status)

            def found(text: str) -> list[str]:
                text = text.replace("<http://ex/", "ex:").replace(">", "")
                return sorted(line.partition(": conflict: ")[2] for line in text.splitlines() if "conflict: " in line)

            self.assertEqual(found(message), found(expected.getvalue()))
            merged_text, _ = _files.merge(*map(document, versions))
            self.assertEqual(rdf.canonicalize(cg.load(files[0])), rdf.canonicalize(merged_text, "turtle"))
        self.assertLessEqual({0, 1}, statuses)

    def test_shapes_and_snapshot_files_that_hold_no_rdf(self) -> None:
        shapes = self.write("shapes.ttl", "")
        for kind, name in (({}, "http://ex/a"), ({"directed": True, "multigraph": True}, "a")):
            g = cg.Graph(**kind)
            g.add_node(name)
            path = self.write("a.chrono", g.commit().to_bytes())
            before = path.read_bytes()
            _, message = run("merge", "--shapes", shapes, path, path, path, status=129)
            self.assertIn("error: --shapes is for RDF, and the merged graph holds something else: ", message)
            self.assertEqual(path.read_bytes(), before)
            run("merge", path, path, path)
        # Weights, and attributes of nodes, are no RDF either, though the edges can be read as triples.
        for weight, attributes in ((2, {}), (1, {"color": "red"})):
            g = cg.Graph(multigraph=True)
            g.add_nodes(["http://ex/a", "http://ex/b"])
            g.add_parallel_edge("http://ex/a", "http://ex/b", weight, key="http://ex/p")
            for key, value in attributes.items():
                g.set_node_attr("http://ex/a", key, value)
            path = self.write("a.chrono", g.commit().to_bytes())
            _, message = run("merge", "--shapes", shapes, path, path, path, status=129)
            self.assertIn("weight 2" if weight == 2 else "has attributes", message)

    def test_every_merge_says_what_the_merge_of_the_graphs_says(self) -> None:
        """Random edits of random layouts: the text that comes out has the triples of the three-way rule."""
        rng = random.Random(7)

        def layout(triples: set[tuple[int, int, int]]) -> str:
            text, by_subject = HEAD, {s: [t for t in triples if t[0] == s] for s in range(6)}
            for s, own in by_subject.items():
                if own and rng.random() < 0.5:
                    rest = " ;\n    ".join(f"ex:p{p} ex:o{o}" for _, p, o in own)
                    text += f"\n# {s}\nex:s{s} {rest} .\n"
                else:
                    text += "".join(f"ex:s{s} ex:p{p} ex:o{o} . # .\n" for _, p, o in own)
            return text

        def edited(triples: set[tuple[int, int, int]]) -> set[tuple[int, int, int]]:
            new = {(rng.randrange(6), rng.randrange(3), rng.randrange(9)) for _ in range(rng.randrange(4))}
            return {t for t in triples if rng.random() < 0.9} | new

        for _ in range(60):
            base = {(rng.randrange(6), rng.randrange(3), rng.randrange(9)) for _ in range(rng.randrange(14))}
            ours, theirs = edited(base), edited(base)
            text, conflicts = merged(layout(ours), layout(base), layout(theirs), favor="union")
            found = {(int(s[-1]), int(p[-1]), int(o[-1])) for s, p, o in rdf.triples(rdf.parse(text, "turtle"))}
            self.assertEqual((found, conflicts), ((ours & theirs) | (ours - base) | (theirs - base), []))

    def test_what_at_most_one_side_has_touched_stays_as_it_is_written(self) -> None:
        """Random files, whose statements and comments all have a number of their own."""
        rng = random.Random(887)
        numbers = iter(range(10**6))
        Statement = dict[str, str]

        def statement() -> Statement:
            n = next(numbers)
            parts = [f":p{n} {n}", *rng.sample([f':q{n} "a # . {n}"', f":r{n} [ :in{n} {n} ]"], rng.randrange(3))]
            return {
                "id": str(n),
                "before": f"# before {n}\n" * rng.randrange(2),
                "text": f":s{rng.randrange(4)} {rng.choice([' ; ', ' ;' + chr(10) + '    ']).join(parts)} .",
                "behind": f"  # behind {n}" * rng.randrange(2),
                "gap": "\n" * rng.randrange(2),
            }

        def edited(statements: list[Statement], side: str) -> list[Statement]:
            out = []
            for old in statements:
                new, n, action = dict(old), old["id"], rng.randrange(12)
                if action == 0:
                    continue
                if action == 1:
                    new["text"] = f"{old['text'][:-1]}; :new{side}{n} {n} ."
                elif action == 2:
                    new["text"] = old["text"].replace(f":p{n} {n}", f":p{n} {n}00{side}")
                elif action == 3:
                    new["before"] = f"# before {n} by {side}\n"
                elif action == 4:
                    new["behind"] = f"  # behind {n} by {side}"
                out.append(new)
            for _ in range(rng.randrange(3)):
                out.insert(rng.randrange(len(out) + 1), statement())
            return out

        def written(groups: list[list[Statement]]) -> str:
            texts = ["".join(s["gap"] + s["before"] + s["text"] + s["behind"] + "\n" for s in g) for g in groups]
            graphs = [f"# graph {n}\n:g{n} {{\n{text}}}  # end {n}\n" for n, text in enumerate(texts[1:])]
            return "# head\n@prefix : <http://e/> .\n" + texts[0] + "".join(graphs)

        def triples(text: str, format: str) -> set[str]:
            # Every blank node says something that no other one says.
            quads = rdf.parse_dataset(text, format)
            inner = {q.subject: q.object for q in quads if q.subject.startswith("_:")}
            return {" ".join(str(part if part is None else inner.get(part, part)) for part in q) for q in quads}

        for round in range(120):
            format = rng.choice(["turtle", "trig"])
            base = [[statement() for _ in range(rng.randrange(1, 6))] for _ in range(1 if format == "turtle" else 3)]
            ours, theirs = ([edited(group, side) for group in base] for side in "12")
            mark, newline = rng.choice(["", "\ufeff"]), rng.choice(["\n", "\r\n"])
            files = [document(mark + written(groups).replace("\n", newline), format) for groups in (ours, base, theirs)]
            with self.subTest(round=round, format=format):
                data, conflicts = _files.merge(*files, favor="union")
                self.assertEqual(conflicts, [])
                text = data.decode()
                self.assertEqual((text.startswith("\ufeff"), "\r\n" in text), (mark != "", newline == "\r\n"))
                self.assertEqual(text.count("\n"), text.count(newline))
                text = text.replace("\r\n", "\n")
                mine, was, other = (triples(f.data.decode(), format) for f in files)
                self.assertEqual(triples(text, format), (mine & other) | (mine - was) | (other - was))
                for constant in (
                    "# head\n",
                    *(f"# {name} {n}\n" for n in range(len(base) - 1) for name in ("graph", "end")),
                ):
                    self.assertEqual(text.count(constant), 1, constant)
                for groups in zip(ours, base, theirs, strict=True):
                    one, old, two = ({s["id"]: s for s in group} for group in groups)
                    for n in {**one, **old, **two}:
                        versions = [group.get(n) for group in (one, old, two)]
                        for part in ("text", "before", "behind"):
                            o, b, t = (None if v is None else v[part] for v in versions)
                            if part != "text" and b is not None and None in (o, t):
                                continue  # the statement is gone, and what it said with it
                            if b in (o, t) and (expected := t if o == b else o):
                                self.assertEqual(text.count(expected), 1, expected)

    def test_statements_of_a_document(self) -> None:
        text = (
            HEAD
            + 'PREFIX a.b: <http://ab/>\nBASE <http://base/>\nex:a.b ex:p 1.5, "x . y", """. " .\n""" . # end . \n'
            + "<#a> ex:q ( 1 2.5 3 ), [ ex:r 'a . b' ]. ex:c ex:p ex:o.# x\n# last\n"
        )
        blocks, tail = _layout.split(text)
        self.assertEqual("".join(map(str, blocks)) + tail, text)
        self.assertEqual(
            [*map(_layout.head, blocks)],
            ["prefix ex", "prefix xsd", "prefix a.b", "base ", "ex:a.b", "<#a>", "ex:c"],
        )
        self.assertEqual(tail, "# last\n")
        blocks, _ = _layout.split(
            "ex:g { ex:a ex:p ex:o . ex:b ex:p 'x' {| ex:q 1 |} . }\n{ ex:c ex:p ex:o }\nGRAPH ex:h {}\n"
        )
        self.assertEqual(len(blocks), 3)

    def test_rdf_xml(self) -> None:
        old, new = self.write("old.owl", OWL), self.write("new.owl", OWL.replace(">bear<", ">brown bear<"))
        self.assertEqual(
            run("text", "--compact", old)[0].splitlines()[:2],
            [":Bear rdf:type owl:Class .", ':Bear rdfs:label "bear" .'],
        )
        changes, _ = run("diff", old, new, status=1)
        self.assertEqual(changes.splitlines(), ['- :Bear rdfs:label "bear" .', '+ :Bear rdfs:label "brown bear" .'])

        def three(ours: str, theirs: str, base: str = OWL, encoding: str = "utf-8") -> tuple[bytes, list[str]]:
            return _files.merge(*(document(text, "rdfxml", encoding) for text in (ours, base, theirs)))

        # The text of both sides is kept where that says the merge, and written anew where it does not.
        ours, theirs = OWL.replace(">lion<", ">the lion<"), OWL.replace(">bear<", ">brown bear<")
        self.assertEqual(three(ours, theirs), (ours.replace(">bear<", ">brown bear<").encode(), []))
        added = [
            OWL.replace("</rdf:RDF>", f'    <owl:Class rdf:about="&zoo;{name}"/>\n</rdf:RDF>')
            for name in ("Seal", "Wolf")
        ]
        data, conflicts = three(added[0], added[1])
        self.assertEqual(conflicts, [])
        classes = {t.subject for t in rdf.triples(rdf.parse(data, "rdfxml")) if t.object == rdf.OWL + "Class"}
        self.assertEqual(classes, {f"http://zoo/{name}" for name in ("Lion", "Bear", "Seal", "Wolf")})
        self.assertIn(b"<owl:Class ", data)
        # A conflict stands in a comment, with what a comment cannot have taken apart.
        data, conflicts = three(ours, OWL.replace(">lion<", ">king -- of beasts<"))
        self.assertEqual(
            conflicts, [':Lion rdfs:label: "lion" has become "the lion" in ours and "king -- of beasts" in theirs']
        )
        self.assertEqual(data.decode(), f"{ours}<!-- CONFLICT {conflicts[0].replace('--', '- -')} -->\n")
        self.assertEqual(rdf.canonicalize(data, "rdfxml"), rdf.canonicalize(ours, "rdfxml"))
        for hyphens, apart in (("---", "- - -"), ("----", "- - - -")):
            data, _ = three(ours, OWL.replace(">lion<", f">a {hyphens} b<"))
            comment = xml.dom.minidom.parseString(data).lastChild
            assert comment is not None
            self.assertIn(f'"a {apart} b" in theirs', comment.toxml())
        # Both sides have added the file, and one is in UTF-16.
        self.assertEqual(three(OWL, OWL, base=""), (OWL.encode(), []))
        wide = OWL.replace("UTF-8", "UTF-16")
        data, conflicts = three(wide, wide.replace(">bear<", ">brown bear<"), wide, encoding="utf-16")
        self.assertEqual((data.decode("utf-16"), conflicts), (wide.replace(">bear<", ">brown bear<"), []))
        data, conflicts = _files.merge(
            document(wide, "rdfxml", "utf-16"), document(OWL, "rdfxml"), document(theirs, "rdfxml")
        )
        self.assertEqual((rdf.canonicalize(data, "rdfxml"), conflicts), (rdf.canonicalize(theirs, "rdfxml"), []))

    def test_warns_once_about_dropped_statements(self) -> None:
        path = self.write("lost.jsonld", '{"@id":"urn:s","missing":1,"other":2,"urn:p":"kept"}')
        text, warning = run("text", path)
        self.assertEqual(text, '<urn:s> <urn:p> "kept" .\n')
        self.assertEqual(len(warning.splitlines()), 1)
        self.assertRegex(warning, r"warning: .*dropped 2 .*unmapped_property.*missing")

    def test_a_merge_says_once_what_becomes_of_keys_without_a_meaning(self) -> None:
        base = """{
  "@context": {"name": "https://zoo/name", "age": "https://zoo/age"},
  "@id": "https://zoo/leo",
  "note": "old",
  "name": "Leo"
}
"""
        noted, renamed = base.replace("old", "new"), base.replace('"Leo"', '"Leopold"')
        aged = noted.replace('"Leo"', '"Leo",\n  "age": "7"')
        near = "what has no meaning in RDF is not merged and"
        both = (
            "(ours has 1, first at 4:3: unmapped_property 'note'; theirs has 1, first at 4:3: unmapped_property 'note')"
        )
        cases: dict[str, tuple[str, str, str | None, list[str]]] = {
            "theirs": (noted, renamed, "old", [f"{near} is as in theirs {both}"]),
            "ours": (renamed, noted, "old", [f"{near} is as in ours {both}"]),
            "anew": (aged, renamed, None, ["written anew: comments and layout are lost", f"{near} is lost {both}"]),
            # Git merges the lines, so nothing is lost.
            "lines": (noted, base.replace("}\n", "}\n\n").replace("{\n", '{\n  "age": "7",\n', 1), "new", []),
            # Only the base has it.
            "gone": (base.replace('  "note": "old",\n', ""), renamed.replace('  "note": "old",\n', ""), None, []),
        }
        for name, (mine, other, note, messages) in cases.items():
            with self.subTest(name):
                ours = self.write("ours.jsonld", mine)
                _, message = run("merge", ours, self.write("base", base), self.write("theirs", other))
                self.assertEqual(
                    [line.removeprefix("warning: ") for line in message.splitlines()],
                    [f"{ours}: {m}" for m in messages],
                )
                self.assertEqual(json.loads(ours.read_bytes()).get("note"), note)

    def test_json_ld(self) -> None:
        base = """{
  "@context": {"zoo": "http://zoo/", "label": "zoo:label", "near": {"@id": "zoo:near", "@type": "@id"}},
  "@id": "zoo:leo",
  "label": "Leo",

  "near": "zoo:tina"
}
"""
        old, new = self.write("old.jsonld", base), self.write("new.jsonld", base.replace('"Leo"', '"Leopold"'))
        self.assertEqual(
            run("text", "--compact", old)[0].splitlines(), ['zoo:leo zoo:label "Leo" .', "zoo:leo zoo:near zoo:tina ."]
        )
        changes, _ = run("diff", old, new, status=1)
        self.assertEqual(changes.splitlines(), ['- zoo:leo zoo:label "Leo" .', '+ zoo:leo zoo:label "Leopold" .'])
        ours, theirs = base.replace('"Leo"', '"Leopold"'), base.replace("zoo:tina", "zoo:bert")
        data, conflicts = _files.merge(*(document(text, "jsonld") for text in (ours, base, theirs)))
        self.assertEqual((data.decode(), conflicts), (ours.replace("zoo:tina", "zoo:bert"), []))
        data, conflicts = _files.merge(*(document(text, "jsonld") for text in (ours, "", theirs)))
        self.assertEqual(conflicts, [])
        self.assertEqual(len(rdf.triples(rdf.parse(data, "jsonld"))), 4)
        broken = self.write("broken.jsonld", "{")
        with self.assertRaisesRegex(_files.NoGraphError, "broken.jsonld: RDF syntax error at line 1"):
            _files.text(_files.read(str(broken)))
        _, message = run("diff", old, broken, status=2)
        self.assertIn("broken.jsonld: RDF syntax error at line 1", message)

    def test_json_ld_rewritten_with_the_current_context(self) -> None:
        context = [{"zoo": "https://zoo/"}, {"name": "zoo:name", "near": {"@id": "zoo:near", "@type": "@id"}}]
        current = {"@context": context, "@id": "zoo:leo", "name": "Leo"}
        ours = self.write("ours.jsonld", json.dumps(current))
        theirs = self.write("theirs.jsonld", '{"@id":"https://zoo/leo","https://zoo/near":{"@id":"https://zoo/tina"}}')
        self.assertEqual(json.loads(run("text", "--context", ours)[0]), current)
        # Both added the file on a single line, so neither side nor Git's merge of lines will do.
        run("merge", ours, self.write("base", ""), theirs)
        self.assertEqual(json.loads(ours.read_bytes()), {**current, "near": "zoo:tina"})
        expected = '<https://zoo/leo> <https://zoo/name> "Leo" ; <https://zoo/near> <https://zoo/tina> .'
        self.assertEqual(rdf.canonicalize(ours), rdf.canonicalize(expected, "turtle"))

    def test_json_ld_is_written_anew_only_if_the_lines_do_not_merge(self) -> None:
        text = (
            '\ufeff{\r\n  "@context": {"@vocab": "https://zoo/"},\r\n'
            '  "@id": "https://zoo/leo",\r\n  "age": "7"\r\n}\r\n'
        )
        first, last = (
            text.replace("{\r\n", '{\r\n  "name": "Leo",\r\n', 1),
            text.replace('"7"', '"7",\r\n  "near": "Tina"'),
        )
        base = self.write("base.jsonld", text)
        ours = self.write("ours.jsonld", first)
        self.assertEqual(run("merge", ours, base, self.write("theirs.jsonld", last)), ("", ""))
        both = last.replace("{\r\n", '{\r\n  "name": "Leo",\r\n', 1)
        self.assertEqual(ours.read_bytes(), both.encode())

        ours = self.write("ours.jsonld", text.replace('"7"', '"7",\r\n  "name": "Leo"'))
        _, message = run("merge", ours, base, self.write("theirs.jsonld", last))
        self.assertEqual(message, f"{ours}: written anew: comments and layout are lost\n")
        data = ours.read_bytes()
        self.assertEqual(json.loads(data), json.loads(both.encode()))
        self.assertEqual((data[:3], data.count(b"\n")), (b"\xef\xbb\xbf", data.count(b"\r\n")))

    def test_the_context_of_a_file_that_is_no_json_ld(self) -> None:
        _, message = run("text", "--context", self.write("zoo.ttl", ZOO), status=2)
        self.assertEqual(message, "error: --context is for JSON-LD files\n")

    def test_json_ld_has_no_common_context_in_an_array(self) -> None:
        nodes = [
            {"@context": {"name": f"urn:{lang}"}, "@id": "urn:cat", "name": name}
            for lang, name in (("en", "Cat"), ("fr", "Chat"))
        ]
        path = self.write("nodes", json.dumps(nodes))
        text, _ = run("text", "--format", "json-ld", "--context", path)
        expected = {"@id": "urn:cat", "urn:en": [{"@value": "Cat"}], "urn:fr": [{"@value": "Chat"}]}
        self.assertEqual(json.loads(text), [expected])

    def test_json_ld_context_that_needs_the_document_base(self) -> None:
        path = self.write("cat.jsonld", '{"@context":{"@vocab":"./"},"@id":"leo","name":"Leo"}')
        text, _ = run("text", "--context", "--base", "https://zoo/", path)
        self.assertEqual(rdf.canonicalize(text, "jsonld"), '<https://zoo/leo> <https://zoo/name> "Leo" .\n')

    def test_json_ld_whose_context_is_in_another_file(self) -> None:
        """The same as with the context in the document."""
        terms = {"zoo": "http://zoo/", "name": "zoo:name", "near": {"@id": "zoo:near", "@type": "@id"}}
        url = "http://zoo/terms?v=1"
        remote = f"{url}={self.write('terms.json', json.dumps({'@context': terms}))}"
        initial = self.write("initial.json", json.dumps(terms))
        base_body = {"@id": "zoo:leo", "name": "Leo"}
        bodies = (base_body | {"near": "zoo:tina"}, base_body, base_body | {"zoo:age": "7"})
        named: dict[str, object] = {"@context": url}
        for own, given in (
            (named, ["--contexts", remote]),
            ({}, ["--expand-context", initial]),
            (named, ["--contexts", remote, "--expand-context", initial]),
            ({"@context": [url, {"née": "zoo:née"}]}, ["--contexts", remote]),
            ({"@context": {"née": "zoo:née"}}, ["--expand-context", initial]),
            # An initial context that the document takes back.
            ({"@context": [None, url]}, ["--contexts", remote, "--expand-context", initial]),
        ):
            with self.subTest(own, given=given):
                files, inline = [], []
                for name, body in zip(("ours", "base", "theirs"), bodies, strict=True):
                    files.append(self.write(f"{name}.jsonld", json.dumps(own | body, ensure_ascii=False)))
                    inline.append(self.write(f"{name}-inline.jsonld", json.dumps({"@context": terms} | body)))
                for style in ([], ["--compact"]):
                    expected = run("text", *style, inline[0])
                    self.assertEqual(run("text", *style, *given, files[0]), expected)
                self.assertEqual(
                    run("diff", *given, files[1], files[2], status=1), run("diff", inline[1], inline[2], status=1)
                )
                self.assertEqual(json.loads(run("text", "--context", *given, files[0])[0]), own | bodies[0])
                # Everything is on one line, so the graph is written anew.
                _, message = run("merge", *given, *files)
                self.assertIn("written anew", message)
                run("merge", *inline)
                self.assertEqual(json.loads(files[0].read_bytes()), own | bodies[0] | bodies[2])
                self.assertEqual(run("text", *given, files[0]), run("text", inline[0]))

        # Without them, a diff fails. A file of another kind may stand beside the JSON-LD.
        path = self.write("zoo.jsonld", json.dumps(named | base_body))
        turtle = self.write("zoo.ttl", '<http://zoo/leo> <http://zoo/name> "Leo" .')
        self.assertEqual(run("diff", "--contexts", remote, turtle, path), ("", ""))
        self.assertIn("loading remote context failed", run("diff", turtle, path, status=2)[1])

    def test_relative_contexts_need_the_base(self) -> None:
        terms = self.write("terms.json", '{"@context":{"@vocab":"http://zoo/"}}')
        path = self.write("leo.jsonld", '{"@context":"../terms","@id":"leo","name":"Leo"}')
        given = ["--base", "http://zoo/cats/", "--contexts", f"http://zoo/terms={terms}"]
        expected = '<http://zoo/cats/leo> <http://zoo/name> "Leo" .'
        self.assertEqual(run("text", *given, path), (expected + "\n", ""))
        text, _ = run("text", "--context", *given, path)
        contexts = {"http://zoo/terms": terms.read_text(encoding="utf-8")}
        self.assertEqual(rdf.canonicalize(text, "jsonld", contexts=contexts), expected + "\n")
        initial = self.write("initial.json", '{"@vocab": "../"}')
        path = self.write("leo.jsonld", '{"@id":"leo","name":"Leo"}')
        given = ["--base", "http://zoo/cats/", "--expand-context", str(initial)]
        self.assertEqual(json.loads(run("text", "--context", *given, path)[0]), {"@id": "leo", "name": "Leo"})

    def test_wrong_options_for_json_ld_stop_the_command(self) -> None:
        """Also where a file that is no graph would not."""
        path = self.write("zoo.jsonld", '{"@context":"http://zoo/terms","@id":"http://zoo/leo","name":"Leo"}')
        terms = self.write("terms.json", '{"@context":{"name":"http://zoo/name"}}')
        there = f"http://zoo/terms={terms}"
        broken, other = self.write("broken.json", "{"), self.write("other.json", '{"name":"http://zoo/name"}')
        wrong = self.write("wrong.json", '{"name":5}')
        for given, why in (
            (["--contexts", "terms.json"], "--contexts takes URL=FILE, not 'terms.json'"),
            (["--contexts", f"terms={terms}"], "terms"),
            (["--contexts", there, "--contexts", there], "--contexts has http://zoo/terms twice"),
            (["--contexts", "http://zoo/terms=missing.json"], "missing.json"),
            (["--contexts", f"http://zoo/terms={broken}"], "broken.json: "),
            (["--contexts", f"http://zoo/terms={other}"], "other.json: a document with a JSON-LD context"),
            (["--expand-context", str(broken)], "broken.json: "),
            (["--expand-context", str(wrong)], "wrong.json: RDF syntax error"),
        ):
            for command, files, status in (("text", 1, 2), ("merge", 3, 129)):
                with self.subTest(given, command=command):
                    out, message = run(command, *given, *[path] * files, status=status)
                    self.assertEqual((out, message[:7]), ("", "error: "))
                    self.assertIn(why, message)
        # They are for no file here.
        zoo, message = self.write("zoo.ttl", ZOO), "error: --contexts and --expand-context are for JSON-LD files\n"
        self.assertEqual(run("text", "--contexts", there, zoo, status=2)[1], message)
        self.assertEqual(run("diff", "--expand-context", terms, zoo, zoo, status=2)[1], message)
        self.assertEqual(run("merge", "--contexts", there, zoo, zoo, zoo, status=129)[1], message)

    def test_files_that_are_no_graphs_are_merged_by_lines(self) -> None:
        broken = ZOO.replace("ex:tina a", "ex:tina a a")
        files = [
            self.write(name, text)
            for name, text in (("a.ttl", broken), ("o.ttl", ZOO), ("b.ttl", ZOO + "ex:x ex:p 1 .\n"))
        ]
        _, message = run("merge", *files)
        self.assertIn("a.ttl: merged line by line instead", message)
        self.assertEqual(files[0].read_text(encoding="utf-8"), broken + "ex:x ex:p 1 .\n")
        # That is for the three files only. A check that somebody wants must not be left out.
        files[0].write_text(ZOO, encoding="utf-8")
        for option, value in (
            ("--shapes", files[0].with_name("none.ttl")),
            ("--base", "no iri"),
            ("--format", "turlte"),
        ):
            run("merge", option, value, *files, status=129)
        self.assertIn("unknown RDF format", run("text", "--format", "turlte", files[0], status=2)[1])
        run("merge", "--shapes", self.write("shapes.ttl", "no shapes"), *files, status=129)
        self.assertEqual(files[0].read_text(encoding="utf-8"), ZOO)

    def test_every_name_of_a_format_means_the_same(self) -> None:
        guide = (Path(__file__).parents[2] / "docs" / "rdf.md").read_text(encoding="utf-8")
        rows = guide.partition("| Format | Names")[2].split("\n\n")[0].splitlines()[2:]
        names = [re.findall(r"`([^`]+)`", row.split("|")[2]) for row in rows]
        self.assertEqual(len(names), 6)
        prefixed = ("@prefix : <http://e/> .\n# Leo\n:leo :age 7 .  # in spring\n", ":{} :age 4 .\n")
        plain = ('# Leo\n<http://e/leo> <http://e/age> "7" .  # in spring\n', '<http://e/{}> <http://e/age> "4" .\n')
        texts = {"ntriples": plain, "nquads": plain, "turtle": prefixed, "trig": prefixed}
        json = '{"@context": {"@vocab": "http://e/"}, "@id": "http://e/leo", "age": 7}\n'
        for short, *others in names:
            start, line = texts.get(short, (OWL if short == "rdfxml" else json, ""))
            added = [start + line.format(name) for name in ("max", "tina")] if line else [start, start]
            rival = [re.sub(r"\b7\b", n, start).replace(">lion<", f">{n}<") for n in ("8", "9")]
            cases = [(added[0], start, added[1]), (rival[0], start, rival[1])]

            def results(name: str, cases: list[tuple[str, str, str]] = cases) -> list[object]:
                out: list[object] = []
                for n, case in enumerate(cases):
                    paths = [self.write(side, text) for side, text in zip("aob", case, strict=True)]
                    documents = [_files.read(str(path), format=name) for path in paths]
                    result = _files.merge(*documents)
                    self.assertEqual(len(result.conflicts), n)
                    out += [result, _files.text(documents[0], compact=True)]
                return out

            expected = results(short)
            for name in (*others, short.upper()):
                self.assertEqual(results(name), expected, name)
        # As it is typed.
        path = self.write("zoo", prefixed[0])
        self.assertEqual(run("text", "--compact", "--format", "ttl", path)[0], ':leo :age "7"^^xsd:integer .\n')

    def test_a_snapshot_file_that_is_none_is_printed_as_it_is(self) -> None:
        for content in ("", "version https://git-lfs.github.com/spec/v1\nsize 12\n"):
            path = self.write("x.chrono", content)
            text, message = run("text", path)
            self.assertEqual(text, content)
            self.assertIn("x.chrono: printed as it is", message)

    def test_unexpected_errors_are_no_conflict_and_no_difference(self) -> None:
        path = str(self.write("zoo.ttl", ZOO))
        for command, function, status in (("merge", "merge", 129), ("diff", "diff", 2), ("text", "text", 2)):
            files = [path] * {"merge": 3, "diff": 2, "text": 1}[command]
            with (
                self.subTest(command),
                mock.patch.object(_files, function, side_effect=RuntimeError("no idea")),
                contextlib.redirect_stderr(io.StringIO()) as messages,
            ):
                self.assertEqual(__main__.main([command, *files]), status)
                self.assertIn("error: unexpected RuntimeError: no idea\n", messages.getvalue())
        # Lists that are nested too deep are no graph.
        deep = '{"@id": "http://e/a", "http://e/p": ' + "[" * 5000 + "]" * 5000 + "}\n"
        files = [
            str(self.write(name, text))
            for name, text in (("a.jsonld", deep), ("o.jsonld", deep), ("b.jsonld", deep + "\n"))
        ]
        _, message = run("merge", *files)
        self.assertIn("a.jsonld: merged line by line instead", message)
        self.assertEqual(Path(files[0]).read_text(encoding="utf-8"), deep + "\n")

    def test_a_merge_that_cannot_be_written_leaves_the_file(self) -> None:
        ours, theirs = ZOO.replace("ex:age 7", "ex:age 8"), ZOO.replace("ex:age 4", "ex:age 5")
        files = [self.write(name, text) for name, text in (("a.ttl", ours), ("o.ttl", ZOO), ("b.ttl", theirs))]
        files[0].chmod(0o600)
        mode = files[0].stat().st_mode
        there = sorted(self.directory.iterdir())
        with (
            mock.patch("os.fsync", side_effect=OSError("the disk is full")),
            contextlib.redirect_stderr(io.StringIO()) as messages,
        ):
            self.assertEqual(__main__.main(["merge", *map(str, files)]), 129)
        self.assertIn("the disk is full", messages.getvalue())
        self.assertEqual(files[0].read_text(encoding="utf-8"), ours)
        run("merge", *files)
        self.assertEqual(files[0].read_text(encoding="utf-8"), ours.replace("ex:age 4", "ex:age 5"))
        self.assertEqual((files[0].stat().st_mode, sorted(self.directory.iterdir())), (mode, there))


class Git(unittest.TestCase):
    """A repository of Git that uses the commands."""

    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        self.git("init", "-q", "-b", "main")
        for name, value in {
            "user.name": "Ann",
            "user.email": "ann@example.org",
            "commit.gpgsign": "false",
            "core.autocrlf": "false",
        }.items():
            self.git("config", name, value)

    def use_the_commands(self) -> None:
        """As ``docs/git.md`` says it."""
        setup = (Path(__file__).parents[2] / "docs" / "git.md").read_text(encoding="utf-8").partition("## Setup")[2]
        blocks = setup.partition("## Diffs")[0].split("```")
        configuration, attributes = (block.partition("\n")[2] for block in (blocks[1], blocks[3]))
        self.assertEqual(configuration.count("git config"), 3)
        for line in configuration.splitlines():
            _, _, name, value = shlex.split(line)
            self.git("config", name, value.replace("python ", f'"{Path(sys.executable).as_posix()}" ', 1))
        (self.directory / ".git" / "info" / "attributes").write_text(attributes)

    def git(self, *args: str, status: int = 0) -> str:
        env = dict(os.environ, PYTHONUTF8="1", GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        done = subprocess.run(["git", *args], capture_output=True, cwd=self.directory, encoding="utf-8", env=env)
        self.assertEqual(done.returncode, status, (args, done.stdout, done.stderr))
        return done.stdout + done.stderr

    def commit(self, text: str, message: str = "x") -> None:
        (self.directory / "zoo.ttl").write_bytes(text.encode())
        self.git("add", "zoo.ttl")
        self.git("commit", "-q", "-m", message)

    def branches(self, base: str, ours: str, theirs: str) -> None:
        self.commit(base)
        self.git("switch", "-q", "-c", "other")
        self.commit(theirs)
        self.git("switch", "-q", "main")
        self.commit(ours)

    def text(self) -> str:
        return (self.directory / "zoo.ttl").read_text(encoding="utf-8")

    def test_what_git_refuses_is_merged(self) -> None:
        ours, theirs = (f"{ZOO}\nex:{name} a ex:Bear .\n" for name in ("anna", "bert"))
        self.branches(ZOO, ours, theirs)
        self.assertIn("CONFLICT", self.git("merge", "other", status=1))
        self.git("merge", "--abort")
        self.use_the_commands()
        self.git("merge", "-q", "--no-edit", "other")
        self.assertEqual(self.text(), f"{ours}\nex:bert a ex:Bear .\n")

    def test_what_git_breaks_is_merged(self) -> None:
        """Git takes both edits, which are lines apart, and the file is no Turtle afterwards."""
        far = "".join(f"    ex:note {n} ;\n" for n in range(9))
        base = ZOO.replace("    ex:age 7 ;", f"{far}    ex:age 7 ;")
        ours = base.replace("ex:livesIn ex:savanna .", "ex:livesIn ex:savanna ;\n    ex:fed true .")
        theirs = base.replace("ex:leo a ex:Lion ;\n", "").replace("    ex:note 0 ;\n", "ex:leo ex:note 0 .\nex:leo\n")
        theirs = theirs.replace("ex:savanna .\n\nex:tina", "ex:savanna .\nex:leo a ex:Lion .\n\nex:tina")
        self.branches(base, ours, theirs)
        self.use_the_commands()
        self.git("merge", "-q", "--no-edit", "other")
        merged_text = rdf.parse(self.text(), "turtle")
        self.assertEqual(
            {*rdf.triples(merged_text)},
            {*rdf.triples(rdf.parse(ours, "turtle"))} | {*rdf.triples(rdf.parse(theirs, "turtle"))},
        )

    def test_json_ld_whose_context_is_a_file_of_the_repository(self) -> None:
        guide = (Path(__file__).parents[2] / "docs" / "git.md").read_text(encoding="utf-8")
        blocks = guide.partition("**Contexts that are somewhere else.**")[2].split("```")
        for line in blocks[1].partition("\n")[2].splitlines():
            _, _, name, value = shlex.split(line)
            self.git("config", name, value.replace("python ", f'"{Path(sys.executable).as_posix()}" ', 1))
        (self.directory / ".git" / "info" / "attributes").write_text(blocks[3].partition("\n")[2])
        (self.directory / "contexts").mkdir()
        (self.directory / "contexts" / "terms.json").write_text('{"@context":{"@vocab":"http://zoo/"}}')
        animals = self.directory / "animals"
        animals.mkdir()

        def commit(**said: str) -> None:
            leo = {"@context": "https://zoo.example/terms", "@id": "http://zoo/leo", **said}
            (animals / "leo.jsonld").write_text(json.dumps(leo) + "\n")
            self.git("add", ".")
            self.git("commit", "-q", "-m", "x")

        commit(name="Leo")
        self.git("switch", "-q", "-c", "other")
        commit(name="Leo", age="7")
        self.git("switch", "-q", "main")
        commit(name="Leopold")
        self.assertIn('\n-<http://zoo/leo> <http://zoo/name> "Leo" .\n', self.git("-C", "animals", "diff", "HEAD~"))
        self.git("-C", "animals", "merge", "-q", "--no-edit", "other")
        self.assertEqual(
            json.loads((animals / "leo.jsonld").read_bytes()),
            {"@context": "https://zoo.example/terms", "@id": "http://zoo/leo", "name": "Leopold", "age": "7"},
        )

    def test_a_name_that_begins_with_a_hyphen(self) -> None:
        self.use_the_commands()
        path = self.directory / "-x.ttl"

        def commit(text: str) -> None:
            path.write_bytes(text.encode())
            self.git("add", "--", "-x.ttl")
            self.git("commit", "-q", "-m", "x")

        ours, theirs = ZOO.replace("ex:age 7", "ex:age 8"), ZOO.replace("# Big cats", "# Cats")
        commit(ZOO)
        path.write_bytes(ours.encode())
        self.assertIn('+<http://ex/leo> <http://ex/age> "8"^^xsd:integer .', self.git("diff"))
        self.git("switch", "-q", "-c", "other")
        commit(theirs)
        self.git("switch", "-q", "main")
        commit(ours)
        self.git("merge", "-q", "--no-edit", "other")
        self.assertEqual(path.read_text(encoding="utf-8"), theirs.replace("ex:age 7", "ex:age 8"))

    def test_a_conflict_stops_the_merge(self) -> None:
        self.branches(ZOO, ZOO.replace("ex:age 7", "ex:age 8"), ZOO.replace("ex:age 7", "ex:age 9"))
        self.use_the_commands()
        message = self.git("merge", "other", status=1)
        self.assertIn('zoo.ttl: conflict: ex:leo ex:age: "7"^^xsd:integer has become', message)
        self.assertIn("UU zoo.ttl", self.git("status", "--short"))
        self.assertTrue(self.text().startswith("# CONFLICT ex:leo ex:age: "))

    def test_a_diff_shows_what_has_changed_in_the_graph(self) -> None:
        self.use_the_commands()
        self.commit(ZOO, "zoo")
        order = ZOO.split("\n\n")
        self.commit("\n\n".join([order[0], *reversed(order[1:])]).replace("ex:age 4", "ex:age 5") + "\n", "reordered")
        shown = [
            line
            for line in self.git("diff", "HEAD~").splitlines()
            if line[:1] in "+-" and line[:3] not in ("+++", "---")
        ]
        age = '<http://ex/tina> <http://ex/age> "{}"^^xsd:integer .'
        self.assertEqual(shown, ["-" + age.format(4), "+" + age.format(5)])
        self.commit(ZOO.replace("ex:", "zoo:"), "another prefix")
        self.commit(ZOO.replace("ex:", "zoo:") + "# the end\n", "a comment")
        self.assertNotIn("<http://ex/", self.git("diff", "HEAD~"))

    def test_a_version_that_is_no_graph_does_not_end_a_diff(self) -> None:
        self.use_the_commands()
        self.commit(ZOO, "zoo")
        self.commit(ZOO.replace("ex:tina a", "ex:tina a a"), "broken")
        self.commit(ZOO.replace("ex:age 7", "ex:age 8"), "corrected")
        log = self.git("log", "-p", "--format=%s")
        self.assertEqual(
            [line for line in log.splitlines() if line in ("corrected", "broken", "zoo")],
            ["corrected", "broken", "zoo"],
        )
        self.assertIn('+<http://ex/leo> <http://ex/age> "8"^^xsd:integer .', log)
        self.assertIn("-ex:tina a a ex:Tiger ;", log)
        self.assertIn("zoo.ttl: printed as it is", log)
        # The same in the middle of a merge that has left the markers of Git in the file.
        self.git("switch", "-q", "-c", "other", "HEAD~")
        self.commit(ZOO.replace("ex:tina a", "ex:tina a a a"), "still broken")
        self.git("merge", "main", status=1)
        self.assertIn("<<<<<<<", self.text())
        self.assertIn("<<<<<<<", self.git("diff"))


if __name__ == "__main__":
    unittest.main()
