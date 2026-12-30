# Graphs in Git

Ontologies, vocabularies, shapes and small knowledge graphs live in Git, as files. Git compares and merges
lines, and the lines of a graph mean nothing by themselves:

- Two branches that each add a class at the end of a file are in conflict, although nothing is wrong. After a
  tool has written the file in another order, the diff has every line.
- Two edits that are some lines apart are merged without a word, although the file is no Turtle afterwards, or
  says that a thing has two prices.

`python -m chronograph` has three commands for files, which read what they say: `text`, `diff` and `merge`. They
work on [RDF documents](rdf.md) and on the files that [`save`](python-api.md#persistence-and-interoperability)
writes. Git uses them after a few lines of configuration. (Many writers, frequent changes, or questions about
the past are what a [repository](semantics.md#repositories) of Chronograph is for. It merges graphs by itself,
and needs no files. [Six merges](alternatives.md#merges) show where Git and other tools go wrong without this.)

## Setup

```sh
git config merge.chronograph.name "merge of graphs"
git config merge.chronograph.driver "python -m chronograph merge --path=%P %A %O %B"
git config diff.chronograph.textconv "python -m chronograph text --"
```

and in the file `.gitattributes`:

```text
*.ttl    merge=chronograph diff=chronograph
*.trig   merge=chronograph diff=chronograph
*.nt     merge=chronograph diff=chronograph
*.nq     merge=chronograph diff=chronograph
*.owl    merge=chronograph diff=chronograph
*.rdf    merge=chronograph diff=chronograph
*.chrono merge=chronograph diff=chronograph
*.jsonld diff=chronograph
```

`.gitattributes` is committed with the files. The configuration is not, because it names a program to run, so
everyone sets it once, for all repositories with `git config --global`. Where it is missing, Git works on lines
as before.

## Diffs

`git diff`, `git show` and `git log -p` now compare statements, one per line in a fixed order. A change of the
order, the layout, the prefixes or the comments is no change of the graph and shows no line:

```diff
--- a/zoo.ttl
+++ b/zoo.ttl
@@ -1,6 +1,6 @@
-<http://zoo/leo> <http://zoo/age> "7"^^xsd:integer .
+<http://zoo/leo> <http://zoo/age> "8"^^xsd:integer .
 <http://zoo/leo> <http://zoo/livesIn> <http://zoo/savanna> .
```

Git asks for the text of each version alone, so the lines do not use the prefixes of the file: another prefix
would change all of them. With `python -m chronograph text --compact --` as the `textconv` they do, and are
shorter (`ex:leo ex:age "8"^^xsd:integer .`). A version that is no graph, because of a syntax error or of the
markers of a conflict, is shown as it is, and so is a `.chrono` file that is no snapshot, such as a pointer of
Git LFS.

Git runs the command for every version that it shows. What the text says depends only on the content of the
version, so Git can keep it, which makes `git log -p` faster from the second time on:

```sh
git config diff.chronograph.cachetextconv true
```

Git makes the texts again when the command changes, but does not notice a new version of Chronograph. If that one
writes other texts, `git update-ref -d refs/notes/textconv/chronograph` removes those that Git has kept.

Two files can also be compared directly, in different formats if need be. That is useful for a comment on a pull
request, and to check that a conversion has changed nothing:

```sh
python -m chronograph diff old.ttl new.nt
```

prints the statements that only one of them has, after `-` or `+`, with the prefixes of both. The exit status is 0 if the graphs are
equal, 1 if they are not, and 2 if a file could not be read. A blank node has a label that follows from what is
said about it, so the same one has the same label in both files.

## Merges

`git merge`, `git rebase` and `git cherry-pick` now merge statements. A merge has what both sides have, and what
one of them has added, with the [rules for RDF](rdf.md#merging-versions). So a statement never needs one that is
gone, and the order in which two branches have written things does not matter.

**Conflicts.** Statements do not contradict each other. But if both sides have replaced the same value, each by
another one, the merge would have two of them. That is a conflict, and so is a different annotation of one
triple. (If one side has only removed the value, the merge has what the other one has put in its place.) The
merge stops as usual, the file has the values of the current branch, and it says so in its first lines and on the
terminal:

```turtle
# CONFLICT ex:leo ex:age: "7"^^xsd:integer has become "8"^^xsd:integer in ours and "9"^^xsd:integer in theirs
```

Correct the value if need be, delete the comment, and `git add` the file. (In RDF/XML the comments are in the last
lines, and JSON has none.) The options `--ours`, `--theirs` and
`--union` (both values) of the command settle such conflicts by a rule, like those of `git merge-file`.

**Shapes.** What two branches do can also be wrong together only: two addresses where one is allowed, or a link to
something whose type has changed. With `--shapes`, the command validates the merge with [SHACL](shacl.md), and a
violation that neither side had is a conflict as well. Snapshot files must hold RDF then, without weights or attributes
of nodes, or the option is an error:

```sh
git config merge.chronograph.driver "python -m chronograph merge --shapes shapes.ttl --path=%P %A %O %B"
```

If the shapes [import others](shacl.md#shapes-graphs-that-import-others) with `owl:imports`, give each with
`--shapes-import IRI=FILE`. The command names an import that is missing on the standard error, and validates
without it.

**What the file looks like.** The text that comes out is the first one of these that says what the merge says:

1. what Git makes of the lines, if it finds no conflict and the result is right. So the comments and the layout of
   both sides stay;
2. the statements of the current branch, with those that the other one has added, changed or removed, also inside
   the braces of a graph in TriG. Every statement stays as it was written, with its comments. Only one that both
   sides have changed is written anew;
3. the text of the current branch;
4. the text of the other one;
5. the whole graph written anew, with the prefixes of the files or, in [JSON-LD](#json-ld), the context of the
   current one. Comments and layout are lost then, and the command says so on the terminal:
   `zoo.ttl: written anew: comments and layout are lost`.

The byte order mark and the line ends are those of the current branch.

RDF/XML and JSON-LD have no statements of their own in the text, so the second one is left out for them. Where both
sides have changed the same lines, the file is written anew, or has the text of one side, and comments can be lost.
A snapshot file keeps the message and the timestamp of the
current branch. If all three snapshots can be written as RDF, nodes follow the merged triples: a node stays
as long as a triple needs it and disappears with its last triple.

If one of the files is no graph, because of a syntax error, say, Git's own merge of the lines is used, with its
markers. Any other error, such as shapes that cannot be read or a `--format` that does not exist, stops the merge.

### JSON-LD

A key such as `"note"` that the context does not map has no meaning in RDF. Only a merge of
the lines can combine such edits. If that fails, the command warns once about omissions in the
two inputs and says whose text it kept, or that the omitted data was lost in a rewrite.
Changes to such keys alone do not produce RDF conflicts, even if both sides edited the same key.

If the two branches have changed different places of a file, Git can usually merge the lines, and the layout stays.
If they have changed the same lines, `merge` mostly has to write the whole graph anew, and says so. Then it uses the
**top-level `@context` of the current file**.
Try `python -m chronograph text --context zoo.jsonld` to see how that file would look after such a rewrite.
Without a common context (for example, an array of nodes with their own contexts), both commands write
expanded JSON-LD. If the context itself needs `--base`, the writer puts that IRI first in the context
as `@base`.

**Contexts that are somewhere else.** Nothing is fetched from the network. If a file names its context by a URL,
say where the document is, with `--contexts URL=FILE`, once for each URL, those that the contexts name
themselves included. The last `=` ends the URL. A context that the files need and do not name is given with
`--expand-context FILE`; they have it before their own. Both are what [`rdf.parse`](rdf.md) calls `contexts` and
`expand_context`. They count for all JSON-LD that the command reads, for `--shapes` too, and it is an error if
there is none. So `*.jsonld` has a driver of its own in Git:

```sh
git config diff.chronograph-jsonld.textconv "python -m chronograph text --contexts https://zoo.example/terms=contexts/terms.json --"
git config merge.chronograph-jsonld.driver "python -m chronograph merge --contexts https://zoo.example/terms=contexts/terms.json --path=%P %A %O %B"
```

```text
*.jsonld merge=chronograph-jsonld diff=chronograph-jsonld
```

Git runs both in the top directory of the working tree, so `contexts/terms.json` can be a file of the repository.
It is read as it is there, for old versions too; after a change of it, remove the texts that Git has kept
(`git update-ref -d refs/notes/textconv/chronograph-jsonld`). In the driver of a merge, `%` in a URL is written
`%%`. A file that is written anew names its context as before. With `--expand-context`, that context is not
written into the file, so `text --context` and `merge` give a document that needs the option again.

Keeping the context does not keep the layout. We tried the W3C `compact/*-out.jsonld` files with a top-level
`@context` and a top-level HTTP(S) `@id` that names a subject, readable without a base or dropped statements. Each
branch added a link to the outermost object (`urn:left` to `urn:a`, `urn:right` to `urn:b`). All 48 merges gave
the expected RDF, wherever the links were. With one at the start of the object and the other one at its end, Git
merged the lines, and all 48 files kept their formatting. With both at the end, Git could not merge the lines, all
48 files were written anew, and **none kept the original formatting**.
Of these, ignoring whitespace and object key order, only `0009`, `0013`, `0024`, `0025`, `0043`, `di06`, `la01`,
`m011`, `m012`, `p001`, `p002` and `r002` changed just the two properties. In `0011` the embedded node
became a separate node in `@graph`; in `0012` the boolean and integer became typed strings.

For files a program writes and reads as RDF, set `*.jsonld merge=chronograph diff=chronograph` if a rewrite
is acceptable. For hand-edited files we recommend only the diff, as above.

## The commands

| Command | |
|---|---|
| `text [--compact \| --context] FILE` | Prints the graph with a line per statement, in a fixed order. For a snapshot file, a line per node and edge. `--compact` shortens IRIs with the prefixes of the file. `--context` writes [JSON-LD](#json-ld) instead. A file that is no graph is printed as it is, with the reason on the standard error. |
| `diff OLD NEW` | Prints the lines of `text` that only one of the two files has. |
| `merge [-p] [--ours \| --theirs \| --union] [--shapes FILE [--shapes-import IRI=FILE]...] [--path NAME] CURRENT BASE OTHER` | Merges what `OTHER` has changed since `BASE` into `CURRENT`, or prints the result with `-p`. The exit status is the number of conflicts, at most 127, and 129 if the command failed. `--path` is the name for messages and for the format, as Git gives the command files with other names. |

All of them take `--format` for files whose names do not tell their format, `--base` for the IRI against
which relative IRIs are resolved, and `--contexts URL=FILE` and `--expand-context FILE` for
[JSON-LD](#json-ld). The tests run them with a real repository of Git
(`tests/python/test_files.py`).

## Limits

- The merge button of GitHub and other servers merges lines, whatever the configuration. Merge locally, or in a
  job of the CI.
- Comments within a statement that both sides have changed are lost, and so is the order of its properties.
- A label such as `_:b1` that several statements use can mean another blank node on the other side. If both sides have
  changed what is said about such nodes, the whole file may be written anew.
- A blank node is what is said about it. If both sides have changed the same one, the merge has two of them, or a
  conflict where a property leads to it. Things that are edited often should have an IRI.
- A merge reads the three files as a whole.
