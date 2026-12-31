<!-- The page of chronograph-vg on PyPI (`readme` in pyproject.toml). PyPI resolves no relative links and
gives headings no anchors, so every link here is absolute; scripts/verify.py checks them. -->

# Chronograph

Versioned graphs for "what if" questions, as a typed Python package on a Rust core. Build a weighted
graph, freeze immutable versions, branch from any of them in constant time, compare and merge them, and
keep answers up to date from version to version: shortest paths, components, flows, rules, ontology
reasoning, standing queries. Every exact incremental answer, such as a distance, a component or the rows of
a query, equals a fresh computation on the same version. The path itself may be
[another one of the same cost](https://yoichiozaki.github.io/chronograph/docs/semantics.html#advancing-an-index-attarget-and-update-policies)
where there are several, and PageRank stays within its error bound. No answer depends on hash order or
threads.

[![Constellation in a browser: a globe with satellites and the fastest routes from Tokyo, a counter at 50,700 versions per second, and a timeline of the last five minutes](https://yoichiozaki.github.io/chronograph/demo/constellation/preview.jpg)](https://yoichiozaki.github.io/chronograph/demo/constellation/)

[Constellation](https://yoichiozaki.github.io/chronograph/demo/constellation/), above, runs in your
browser: every link that appears between its satellites, disappears or changes its latency is a version of
the network, and the fastest routes are exact in each of them.

[Documentation](https://yoichiozaki.github.io/chronograph/) ·
[Playground](https://yoichiozaki.github.io/chronograph/playground/) ·
[Changelog](https://yoichiozaki.github.io/chronograph/changelog.html) ·
[Source](https://github.com/yoichiozaki/chronograph)

## Install

```bash
pip install chronograph-vg
```

The distribution is `chronograph-vg` and the module `chronograph`. The project named `chronograph` on
PyPI is an unrelated stopwatch library with a module of the same name: do not install both in one
environment.

The wheels need no other Python package. They target CPython 3.11–3.15 and its free-threaded builds
3.14t and 3.15t on Linux (glibc 2.28+ or musl 1.2+), macOS 11+ and Windows, each on x86-64 and ARM64.
Each wheel gets a clean installation and acceptance tests. The
[support table](https://yoichiozaki.github.io/chronograph/docs/stability.html#supported-platforms)
lists where the full suite runs. For 3.15 use pip 26.1 or newer, or a current uv. The source
distribution builds with Rust 1.88 or newer.

## Two what-if branches

```python
import chronograph as cg

base = cg.from_edges(
    [("Tokyo", "Nagoya", 3), ("Nagoya", "Osaka", 2), ("Tokyo", "Osaka", 9), ("Osaka", "Fukuoka", 4)],
    directed=True,
)
paths = cg.sssp(base, "Tokyo", policy="dynamic")

express = base.branch()  # shares all storage with `base`
express.add_edge("Tokyo", "Fukuoka", 6)
express = express.commit("new link")

closure = base.branch()
closure.remove_edge("Nagoya", "Osaka")
closure = closure.commit("closure")

faster, slower = paths.at(express), paths.at(closure)
assert faster.mode == slower.mode == "incremental"  # neither was computed from scratch
assert [p.distance_to("Fukuoka") for p in (paths, faster, slower)] == [9, 6, 13]
assert paths.diff(slower) == {"Osaka": (5, 9), "Fukuoka": (9, 13)}

both = cg.merge(express, closure, "both changes")
links = cg.query(both, "MATCH (a)-[r]->(b) WHERE id(b) = 'Fukuoka' RETURN a, weight(r) AS hours ORDER BY hours")
assert links.rows == (("Osaka", 4), ("Tokyo", 6))
```

The baseline stays as it is, and so does every other version. The
[recipes](https://yoichiozaki.github.io/chronograph/docs/recipes.html) and the
[Python guide](https://yoichiozaki.github.io/chronograph/docs/python-api.html) go on from here.
[Compared with other tools](https://yoichiozaki.github.io/chronograph/docs/alternatives.html) shows how the
same jobs are done with NetworkX, igraph, NetworKit, SciPy, Git, rdflib, Oxigraph and others, what is hard about
that, what you gain here, and when to take the other tool.

## Code written for NetworkX

Installed next to NetworkX, the package is a [backend](https://yoichiozaki.github.io/chronograph/docs/networkx.html) of it:
247 functions run natively in code that stays as it is, and give what NetworkX gives. A version is a graph for them, too.

```python
import chronograph as cg
import networkx as nx

roads = nx.Graph([("a", "b"), ("b", "c"), ("a", "c"), ("c", "d")])
assert nx.shortest_path(roads, "a", "d", backend="chronograph") == ["a", "c", "d"]

closed = cg.from_networkx(roads).branch()
closed.remove_edge("a", "c")
assert nx.shortest_path(closed.commit("closed"), "a", "d") == ["a", "b", "c", "d"]
```

## What you get

- **Versions**: [diffs and three-way merges](https://yoichiozaki.github.io/chronograph/docs/semantics.html)
  that report every conflict or settle it by your rule, time travel, `rebase`, `amend` and `revert`, multigraphs,
  typed attributes,
  and [repositories](https://yoichiozaki.github.io/chronograph/docs/semantics.html#repositories) with
  content-addressed commits that processes and machines share.
- **Incremental indexes**: shortest paths, connectivity, strong components, triangles, core numbers,
  maximum flow, minimum spanning forests, dominator trees and PageRank
  ([how they work](https://yoichiozaki.github.io/chronograph/docs/algorithms.html)).
- **Queries**: a subset of [openCypher](https://yoichiozaki.github.io/chronograph/docs/query.html) with
  updates, [SPARQL](https://yoichiozaki.github.io/chronograph/docs/sparql.html) (1.1, with the triple terms of 1.2)
  and [Datalog](https://yoichiozaki.github.io/chronograph/docs/datalog.html);
  [standing queries](https://yoichiozaki.github.io/chronograph/docs/standing-queries.html) that stay up to date, and
  the history of what a query has returned.
- **Knowledge graphs**: [RDF 1.2](https://yoichiozaki.github.io/chronograph/docs/rdf.html) in Turtle, TriG,
  N-Triples, N-Quads, RDF/XML and JSON-LD, [diffs and merges in Git](https://yoichiozaki.github.io/chronograph/docs/git.html),
  [RDFS and OWL 2 RL reasoning, ontology alignment and repair](https://yoichiozaki.github.io/chronograph/docs/ontology.html)
  and [SHACL](https://yoichiozaki.github.io/chronograph/docs/shacl.html) validation.
- **[More than 300 algorithms](https://yoichiozaki.github.io/chronograph/docs/library.html)** in the
  spirit of NetworkX, and exact
  [linear programming](https://yoichiozaki.github.io/chronograph/docs/linear-programming.html) with
  verified certificates.
- **Conversions** from and to NetworkX, rdflib and
  [data frames](https://yoichiozaki.github.io/chronograph/docs/semantics.html#arrow-tables)
  (PyArrow, Polars, pandas, DuckDB), and arrays for SciPy, igraph, rustworkx and NetworKit.
- **Python**: type stubs, exceptions that are also the built-in ones, the GIL released during native work,
  workspaces that threads can share, and calls that Ctrl+C or a time limit stops without a trace.

Chronograph is alpha software: see what is
[stable](https://yoichiozaki.github.io/chronograph/docs/stability.html), and the
[FAQ](https://yoichiozaki.github.io/chronograph/docs/faq.html).

## License

Licensed under [MIT](https://github.com/yoichiozaki/chronograph/blob/main/LICENSE-MIT) OR
[Apache-2.0](https://github.com/yoichiozaki/chronograph/blob/main/LICENSE-APACHE), at your option. The
wheels also contain Rust code of the standard library, PyO3 and a few small crates (MIT OR Apache-2.0) and
tables made from the Unicode Character Database (Unicode License v3); their notices are in
[THIRD-PARTY-NOTICES.txt](https://github.com/yoichiozaki/chronograph/blob/main/THIRD-PARTY-NOTICES.txt),
which every wheel and source distribution carries. The musl wheels also bundle the GCC runtime
`libgcc_s`; its package and version are in `sboms/auditwheel.cdx.json` in the wheel's `.dist-info`
directory.
