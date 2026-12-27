# chronograph-core

Versioned graphs for "what if" questions, without dependencies. Build a weighted graph, freeze
immutable versions, branch from any of them in constant time, compare and merge them, and keep
indexes up to date from version to version. Every exact incremental result, such as a distance, a
component or a flow value, equals a fresh computation on the same version. The path itself may be
[another one of the same cost](https://yoichiozaki.github.io/chronograph/docs/semantics.html#advancing-an-index-attarget-and-update-policies)
where there are several, and PageRank stays within its error bound. No result depends on hash order or
threads.

```rust
use chronograph_core::{Error, Graph, ShortestPaths, UpdateMode, diff, merge};

fn main() -> Result<(), Error> {
    let mut g = Graph::directed();
    g.add_nodes(["Tokyo", "Nagoya", "Osaka", "Fukuoka"])?;
    g.add_edges([("Tokyo", "Nagoya", 3), ("Nagoya", "Osaka", 2), ("Osaka", "Fukuoka", 4)])?;
    let base = g.commit("baseline");
    let paths = ShortestPaths::build(&base, "Tokyo")?;

    // Two ideas, each on a branch of its own. The baseline stays as it is.
    let mut express = base.branch();
    express.add_edge("Tokyo", "Fukuoka", 6)?;
    let express = express.commit("new link");
    let mut faster = base.branch();
    faster.set_weight("Nagoya", "Osaka", 1)?;
    let faster = faster.commit("faster line");

    let fast = paths.at(&express)?; // incremental: only the new arc is examined
    assert_eq!(fast.mode(), UpdateMode::Incremental);
    assert_eq!(paths.distance_to("Fukuoka")?, Some(9));
    assert_eq!(fast.distance_to("Fukuoka")?, Some(6));
    assert_eq!(diff(&base, &express)?.added_edges.len(), 1);

    let both = merge(&express, &faster, "both ideas")?;
    assert_eq!(fast.at(&both)?.distance_to("Osaka")?, Some(4));
    Ok(())
}
```

- **Versions**: time travel, three-way merges that report every conflict, `rebase`, `amend` and
  `revert`, and [repositories](https://yoichiozaki.github.io/chronograph/docs/semantics.html#repositories)
  with content-addressed commits that processes and machines share.
- **[Incremental indexes](https://yoichiozaki.github.io/chronograph/docs/algorithms.html)**: shortest
  paths, connectivity, strong components, triangles, core numbers, maximum flow, spanning forests,
  dominator trees and PageRank, and an
  [extension API](https://yoichiozaki.github.io/chronograph/docs/extension.html) for your own.
- **Queries**: a subset of [openCypher](https://yoichiozaki.github.io/chronograph/docs/query.html) with
  updates, [standing queries](https://yoichiozaki.github.io/chronograph/docs/standing-queries.html),
  [Datalog](https://yoichiozaki.github.io/chronograph/docs/datalog.html) and
  [SPARQL](https://yoichiozaki.github.io/chronograph/docs/sparql.html) (1.1, with the triple terms of 1.2).
- **Knowledge graphs**: [RDF 1.2](https://yoichiozaki.github.io/chronograph/docs/rdf.html),
  [RDFS and OWL 2 RL reasoning, ontology alignment and repair](https://yoichiozaki.github.io/chronograph/docs/ontology.html)
  and [SHACL](https://yoichiozaki.github.io/chronograph/docs/shacl.html) validation.
- **[More than 300 algorithms](https://yoichiozaki.github.io/chronograph/docs/library.html)** on any
  version, and exact [linear programming](https://yoichiozaki.github.io/chronograph/docs/linear-programming.html)
  with verified certificates.

It needs Rust 1.88 or later, contains no `unsafe` code, and shares its version number with the Python
package. See the [documentation](https://yoichiozaki.github.io/chronograph/), the
[changelog](https://yoichiozaki.github.io/chronograph/changelog.html) and what is
[stable](https://yoichiozaki.github.io/chronograph/docs/stability.html).

## License

Licensed under [MIT](https://github.com/yoichiozaki/chronograph/blob/main/LICENSE-MIT) OR
[Apache-2.0](https://github.com/yoichiozaki/chronograph/blob/main/LICENSE-APACHE), at your option.

The package also contains third-party material, with its licenses: tables made from the Unicode
Character Database (Unicode License v3, quoted in `src/regex/unicode.rs`), and data that only the tests
read and that is not compiled into the library, the W3C test suites for RDF, SPARQL and SHACL and part
of the openCypher TCK (each with its license file in `tests/data`).
