# openCypher TCK subset

This directory vendors part of the [openCypher](https://github.com/opencypher/openCypher)
Technology Compatibility Kit (TCK): the feature files of the clauses and expressions that
Chronograph's query language implements, unmodified.

- **Source:** `https://github.com/opencypher/openCypher`, directory `tck/features`, commit
  `677cbafabb8c3c5eed458fd3b1ec0daec8d67d23` (2026-03-20).
- **License:** Apache License 2.0. [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE) are copied
  verbatim from the root of that repository; every feature file keeps its license header. These
  files are test data: the source distribution and the crate carry them for their tests, nothing in
  them is compiled into Chronograph or shipped in a wheel.
- **Files:** `features/clauses/{create,delete,merge,remove,set,union,unwind,with,with-where,
  with-skip-limit,with-orderBy}/*.feature`, `features/clauses/match/Match7.feature` (`OPTIONAL
  MATCH`), `features/expressions/{conditional,existentialSubqueries,quantifier}/*.feature`,
  `features/expressions/pattern/Pattern1.feature` (pattern predicates) and
  `features/expressions/list/List12.feature` (list comprehensions): 75 files, 637 scenarios
  (1,359 cases once scenario outlines are expanded).

`crates/chronograph-core/tests/tck.rs` runs every scenario against `execute` (`cargo test -p
chronograph-core --test tck -- --nocapture` prints the counts). The scenarios listed in
[`exclusions.txt`](exclusions.txt) are expected to fail, each for the reason given there, and
the runner fails when a listed scenario passes or fails for another reason, or an unlisted one
fails, so the list stays exact. The reasons are features outside the query language (named paths
and path values, temporal values, `rand()`, `split()`), the graph model (a simple graph holds one
relationship per pair and direction; labels and relationship types are the attributes `label`,
`labels` and `type`, which `keys()` and `properties()` therefore list; attributes may hold maps),
documented grouping rules that are more permissive than the TCK, and type errors, which are
raised when a row reaches the expression and not before the statement runs. See
[the query language](https://yoichiozaki.github.io/chronograph/docs/query.html#conformance) for the summary.

A scenario that expects an error passes only with that error. The table `REPORTED_AS` of the
runner lists how Chronograph reports each error the TCK names (another error, such as an unknown
function that hides the one under test, fails the scenario), and the phase is checked by running
the statement again from no rows: an error of compile time must still be raised, one of runtime
must not. A test of the runner makes every negative scenario fail with wrong errors.
