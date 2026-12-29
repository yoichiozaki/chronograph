"""Graphs in files: ``python -m chronograph text``, ``diff`` and ``merge``, and what Git does with them."""

from __future__ import annotations

import json
import os
import random
import re
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import chronograph as cg
from chronograph import _files, rdf, shacl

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


def document(text: str, format: str = "turtle", encoding: str = "utf-8") -> _files.Document:
    return _files.Document("zoo", text.encode(encoding), format)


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

    def test_statements_of_a_document(self) -> None:
        text = (
            HEAD
            + 'PREFIX a.b: <http://ab/>\nBASE <http://base/>\nex:a.b ex:p 1.5, "x . y", """. " .\n""" . # end . \n'
            + "<#a> ex:q ( 1 2.5 3 ), [ ex:r 'a . b' ]. ex:c ex:p ex:o.# x\n# last\n"
        )
        blocks, tail = _files._blocks(text)
        self.assertEqual("".join(map(str, blocks)) + tail, text)
        self.assertEqual(
            [*map(_files._head, blocks)],
            ["prefix ex", "prefix xsd", "prefix a.b", "base ", "ex:a.b", "<#a>", "ex:c"],
        )
        self.assertEqual(tail, "# last\n")
        blocks, _ = _files._blocks(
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
        for option, value in (("--shapes", files[0].with_name("none.ttl")), ("--base", "no iri")):
            run("merge", option, value, *files, status=129)
        run("merge", "--shapes", self.write("shapes.ttl", "no shapes"), *files, status=129)
        self.assertEqual(files[0].read_text(encoding="utf-8"), ZOO)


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
