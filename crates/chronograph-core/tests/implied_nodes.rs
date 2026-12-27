//! Nodes that follow from their edges (`Nodes::Implied`), in every function that applies the
//! three-way rule: small graphs with each combination of edges, attributes and nodes that stand
//! alone, and random histories of RDF against a model that knows sets of triples only.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use chronograph_core::rdf::{self, Format, ParseOptions, Prefixes};
use chronograph_core::sparql::{self, UpdateOptions};
use chronograph_core::{
    Attrs, Conflict, Error, Graph, GraphDiff, Nodes, Repository, Result, Snapshot, Value,
    amend_with, diff, merge_bases, merge_changes_with, merge_with, rebase_with, revert_with,
};
use common::Rng;

/// A repository in a directory of its own, which goes with it.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> (Scratch, Repository) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("chronograph-implied-{}-{n}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        let repo = Repository::init(&dir).unwrap();
        (Scratch(dir), repo)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a function that applies the rule returns, with the conflicts of a replay as those of a merge.
type Applied = std::result::Result<Snapshot, Vec<Conflict>>;

fn applied(result: Result<Snapshot>) -> Applied {
    result.map_err(|e| match e {
        Error::MergeConflict(conflicts) | Error::ReplayConflict { conflicts, .. } => conflicts,
        other => panic!("{other:?}"),
    })
}

fn apply(on: &Snapshot, changes: &GraphDiff) -> Result<Snapshot> {
    let mut w = on.branch();
    w.apply_diff_with(changes, Nodes::Implied)?;
    Ok(w.commit("applied"))
}

/// The second of two writers that have both started from `base` publishes `theirs`.
fn publish(base: &Snapshot, ours: &Snapshot, theirs: &Snapshot) -> Result<Snapshot> {
    let (_dir, repo) = Scratch::new();
    let start = repo.publish("main", base, None)?.commit_id();
    repo.publish("main", ours, Some(start))?;
    let published = repo.publish_with("main", theirs, Some(start), Nodes::Implied)?;
    assert_eq!(repo.get_ref("main")?, Some(published.commit_id()));
    Ok(published)
}

// ------------------------------------------------------------------ small graphs, in words

/// The edge of a multigraph that the word `a>b` names.
const KEY: &str = "edge";

/// What a word gives a value to: a node, an edge or an attribute of either.
type Element = (String, Option<String>, Option<String>);

/// A graph in words: `a>b:5` is an edge with a weight (or 1), `a.k:3` an attribute of a node and
/// `a>b.k:3` one of an edge, and `a` a node. A node that another word names need not be listed.
fn elements(words: &str) -> BTreeMap<Element, i64> {
    let mut out = BTreeMap::new();
    for word in words.split_whitespace() {
        let (what, value) = word.split_once(':').unwrap_or((word, "1"));
        let (ends, key) = what
            .split_once('.')
            .map_or((what, None), |(e, k)| (e, Some(k)));
        let (u, v) = ends
            .split_once('>')
            .map_or((ends, None), |(u, v)| (u, Some(v)));
        for n in [Some(u), v].into_iter().flatten() {
            out.entry((n.into(), None, None)).or_insert(1);
        }
        let element = (u.into(), v.map(str::to_string), key.map(str::to_string));
        out.insert(element, value.parse().unwrap());
    }
    out
}

/// A commit on `on` that gives it the content of `words`.
fn commit(on: &Snapshot, words: &str) -> Snapshot {
    let mut g = on.branch();
    let (now, then) = (content(on), elements(words));
    let rank = |x: &Element| (x.1.is_some(), x.2.is_some());
    let mut gone: Vec<_> = now.keys().filter(|x| !then.contains_key(x)).collect();
    gone.sort_by_key(|x| (!rank(x).1, !rank(x).0));
    for (u, v, k) in gone {
        match (v.as_deref(), k.as_deref()) {
            (None, None) => g.remove_node(u),
            (None, Some(k)) => g.remove_node_attr(u, k),
            (Some(v), None) if g.is_multigraph() => g.remove_parallel_edge(u, v, KEY),
            (Some(v), None) => g.remove_edge(u, v),
            (Some(v), Some(k)) => g.remove_edge_attr(u, v, k),
        }
        .unwrap();
    }
    let mut new: Vec<_> = then.iter().filter(|(x, n)| now.get(x) != Some(n)).collect();
    new.sort_by_key(|(x, _)| (rank(x).1, rank(x).0));
    for (x @ (u, v, k), &n) in new {
        let (w, there) = (n as u64, now.contains_key(x));
        match (v.as_deref(), k.as_deref()) {
            (None, None) => g.add_node(u),
            (None, Some(k)) => g.set_node_attr(u, k, n),
            (Some(v), None) if g.is_multigraph() => match there {
                true => g.set_parallel_edge(u, v, KEY, w, Attrs::new()),
                false => g
                    .add_parallel_edge(u, v, Some(KEY), w, Attrs::new())
                    .map(drop),
            },
            (Some(v), None) if there => g.set_weight(u, v, w),
            (Some(v), None) => g.add_edge(u, v, w),
            (Some(v), Some(k)) => g.set_edge_attr(u, v, k, n),
        }
        .unwrap();
    }
    let made = g.commit(words);
    assert_eq!(content(&made), then);
    made
}

fn content(s: &Snapshot) -> BTreeMap<Element, i64> {
    let mut out = BTreeMap::new();
    let number = |value: &Value| match value {
        Value::Int(n) => *n,
        other => panic!("{other:?}"),
    };
    for n in s.nodes() {
        for (k, value) in s.node_attrs(&n).unwrap().iter() {
            out.insert((n.to_string(), None, Some(k.to_string())), number(value));
        }
        out.insert((n.to_string(), None, None), 1);
    }
    for (u, v, w) in s.edges() {
        let element = |k: Option<&str>| (u.to_string(), Some(v.to_string()), k.map(str::to_string));
        out.insert(element(None), w as i64);
        if !s.is_multigraph() {
            for (k, value) in s.edge_attrs(&u, &v).unwrap().iter() {
                out.insert(element(Some(k)), number(value));
            }
        }
    }
    out
}

fn root(directed: bool, multi: bool) -> Snapshot {
    let mut g = match multi {
        true => Graph::new_multi(directed),
        false => Graph::new(directed),
    };
    g.commit("empty")
}

/// Applies what leads from `base` to `theirs` to `ours`, with everything that can.
fn every_way(empty: &Snapshot, words: [&str; 3]) -> [(&'static str, Result<Snapshot>); 7] {
    let [base, ours, theirs] = words;
    let start = commit(empty, base);
    let [a, b] = [ours, theirs].map(|words| commit(&start, words));
    let change = |a, b| diff(a, b).unwrap();
    let undone = commit(&commit(empty, theirs), base);
    let implied = Nodes::Implied;
    let all = merge_changes_with(&a, &b, implied).unwrap();
    let correction = change(&start, &a);
    [
        ("merge", merge_with(&a, &b, "", None, implied)),
        ("apply_diff", apply(&a, &change(&start, &b))),
        ("merge_changes", apply(&a, &all)),
        ("rebase", rebase_with(&b, &a, implied)),
        (
            "amend",
            amend_with(&b, start.version_id(), &correction, "", implied),
        ),
        (
            "revert",
            revert_with(&commit(&undone, ours), undone.version_id(), "", implied),
        ),
        ("publish", publish(&start, &a, &b)),
    ]
}

/// The elements that conflicts are about, in words; those about a node are none.
fn in_words(conflicts: &[Conflict]) -> Vec<String> {
    let edge = |u: &String, v: &String| format!("{u}>{v}");
    let word = |c: &Conflict| match c {
        Conflict::Edge { u, v, .. } => edge(u, v),
        Conflict::Attribute {
            u, v: Some(v), key, ..
        } if key == KEY => edge(u, v),
        Conflict::Attribute { u, v, key, .. } => {
            format!("{}.{key}", v.as_ref().map_or(u.clone(), |v| edge(u, v)))
        }
        Conflict::MissingAttributeTarget { u, v: Some(v), key } => format!("no {u}>{v} for {key}"),
        Conflict::AttributesInUse {
            u,
            v: Some(v),
            keys,
        } => format!("{u}>{v} has {keys:?}"),
        about_a_node => panic!("{about_a_node}"),
    };
    conflicts.iter().map(word).collect()
}

fn check(name: &str, result: Applied, expected: std::result::Result<&str, &str>) {
    match (result, expected) {
        (Ok(s), Ok(words)) => assert_eq!(content(&s), elements(words), "{name}"),
        (Err(conflicts), Err(words)) => assert_eq!(in_words(&conflicts), [words], "{name}"),
        (result, _) => panic!("{name}: {result:?} instead of {expected:?}"),
    }
}

#[test]
fn nodes_follow_from_edges_and_attributes_in_every_function() {
    // The common version, two that come of it, and what both together give.
    let rows = [
        // An edge brings its ends, although one side has removed them; also one to the node itself.
        ("a>b a>x", "a>b", "a>b a>x b>x", Ok("a>b b>x")),
        ("a>b a>x", "a>b", "a>b a>x x>x", Ok("a>b x>x")),
        ("a>x", "", "a>x a>b x>y", Ok("a>b x>y")),
        ("a>b a>x", "a>b:2 a>x", "a>b b>x", Ok("a>b:2 b>x")),
        // A node goes with its last edge, also if each side has taken another one of them.
        ("a>b a>x b>x", "a>b b>x", "a>b a>x", Ok("a>b")),
        ("a>b a>x x>x", "a>b x>x", "a>b a>x", Ok("a>b")),
        ("a>x b>x", "a>x", "b>x", Ok("")),
        ("a>b b>x c>x", "a>b", "a>b b>x c>x a>c", Ok("a>b a>c")),
        // An attribute holds its node like an edge.
        ("a>b a>x", "a>b", "a>b a>x x.k", Ok("a>b x.k")),
        ("a>b a>x x.k", "a>b x.k", "a>b a>x", Ok("a>b")),
        (
            "a>b a>x x.k x.l",
            "a>b a>x x.k",
            "a>b x.k x.l",
            Ok("a>b x.k"),
        ),
        ("a>b x.k", "a>b", "a>b x.k x>x", Ok("a>b x>x")),
        // Both sides have given one thing another value.
        ("a>b", "a>b:2", "a>b:3", Err("a>b")),
        ("a>b", "", "a>b:3", Err("a>b")),
        ("a>b", "a>b a>x:2", "a>b a>x:3", Err("a>x")),
        ("a>x", "a>x x.k:2", "a>x x.k:3", Err("x.k")),
        ("a>b x.k", "a>b", "a>b x.k:2", Err("x.k")),
    ];
    let pairs = [
        // The attributes of an edge need it, unless it is a parallel edge that has them itself.
        ("a>b", "", "a>b a>b.k", "no a>b for k", "a>b has [\"k\"]"),
        ("a>b a>b.k", "a>b", "a>b a>b.k:2", "a>b.k", "a>b.k"),
    ];
    for (directed, multi) in [(true, true), (true, false), (false, true), (false, false)] {
        let empty = root(directed, multi);
        let check_both = |base, one, two, expected: [_; 2]| {
            for ([ours, theirs], expected) in [[one, two], [two, one]].into_iter().zip(expected) {
                for (name, result) in every_way(&empty, [base, ours, theirs]) {
                    let name = format!("{name}: {base} | {ours} | {theirs} ({directed} {multi})");
                    check(&name, applied(result), expected);
                }
            }
        };
        for (base, one, two, both) in rows {
            check_both(base, one, two, [both, both]);
        }
        for (base, one, two, there, back) in pairs {
            if !multi {
                check_both(base, one, two, [Err(there), Err(back)]);
            }
        }
    }
}

/// A merge does not say that its nodes follow from their edges. Whoever makes it again finds that out,
/// in the process that has made it and after a load, also if nobody asks for it.
#[test]
fn a_merge_is_made_again_with_the_rule_that_made_it() {
    let base = commit(&root(true, true), "a>b a>x b>x");
    let [a, b] = ["a>b b>x", "a>b a>x"].map(|words| commit(&base, words));
    let merged = merge_with(&a, &b, "x is gone", None, Nodes::Implied).unwrap();
    assert_eq!(content(&merged), elements("a>b"));
    let bases = [
        ("a>b a>x b>x a>c", "a>b a>c"),
        ("a>b a>x b>x x>y", "a>b x>y"), // x has another edge here
    ];
    for (words, expected) in bases {
        let onto = commit(&base, words);
        let (dir, repo) = Scratch::new();
        let ids = [&merged, &onto].map(|s| repo.store(s).unwrap());
        let elsewhere = Repository::open(&dir.0).unwrap();
        let loaded = ids.map(|id| elsewhere.load(id).unwrap());
        let mut made = BTreeSet::new();
        for [merged, onto] in [[merged.clone(), onto], loaded] {
            for nodes in [Nodes::Explicit, Nodes::Implied] {
                let tip = rebase_with(&merged, &onto, nodes).unwrap();
                assert_eq!(content(&tip), elements(expected), "{nodes:?}");
                made.insert(tip.commit_id());
            }
        }
        assert_eq!(made.len(), 1, "one history, however it was made");
    }
}

// ------------------------------------------------------------------ RDF, as sets of triples

/// Subject, predicate, object, and the name of the graph (empty for the default graph).
type Triple = [String; 4];
/// The triples of a version, each with the number that annotates it (0: none).
type Triples = BTreeMap<Triple, i64>;
/// What becomes of a set of triples, or those that have two new values.
type Expected = std::result::Result<Triples, BTreeSet<Triple>>;

/// `ours` with what leads from `before` to `after`.
fn three_way(ours: &Triples, before: &Triples, after: &Triples) -> Expected {
    let (mut out, mut conflicts) = (ours.clone(), BTreeSet::new());
    for t in before.keys().chain(after.keys()) {
        let [now, old, new] = [ours, before, after].map(|triples| triples.get(t));
        if old == new || now == new {
            continue;
        }
        match new {
            _ if now != old => drop(conflicts.insert(t.clone())),
            Some(&n) => drop(out.insert(t.clone(), n)),
            None => drop(out.remove(t)),
        }
    }
    match conflicts.is_empty() {
        true => Ok(out),
        false => Err(conflicts),
    }
}

/// The triples as TriG, and as SPARQL wants data.
fn text(triples: &Triples) -> String {
    let mut out = String::new();
    for ([s, p, o, g], n) in triples {
        let note = match n {
            0 => String::new(),
            n => format!(" {{| <urn:note> {n} |}}"),
        };
        out += &match g.as_str() {
            "" => format!("{s} {p} {o}{note} .\n"),
            g => format!("GRAPH {g} {{ {s} {p} {o}{note} }}\n"),
        };
    }
    out
}

fn nquads(s: &Snapshot) -> String {
    rdf::serialize(s, Format::NQuads, &Prefixes::new()).unwrap()
}

fn load(on: &Snapshot, triples: &Triples, message: &str) -> Snapshot {
    let mut w = on.branch();
    rdf::load_into(
        &mut w,
        &text(triples),
        Format::TriG,
        &ParseOptions::default(),
    )
    .unwrap();
    w.commit(message)
}

/// The triple of a parallel edge.
fn triple(u: &str, key: &str, v: &str) -> Triple {
    let term = |id: &str| match id.starts_with('"') {
        true => id.to_string(),
        false => format!("<{id}>"),
    };
    let (p, g) = key
        .split_once(' ')
        .map_or((key, None), |(p, g)| (p, Some(g)));
    [term(u), term(p), term(v), g.map_or(String::new(), term)]
}

fn triples_of(s: &Snapshot) -> Triples {
    let edges = s.parallel_edges().unwrap();
    let note = |attrs: &Attrs| match attrs.get("urn:note") {
        Some(Value::Int(n)) => *n,
        None => 0,
        other => panic!("{other:?}"),
    };
    let known = edges
        .iter()
        .map(|e| (triple(&e.u, &e.key, &e.v), note(&e.attrs)));
    known.collect()
}

fn same(name: &str, result: Applied, expected: &Expected) {
    match (result, expected) {
        (Ok(s), Ok(triples)) => {
            assert_eq!(&triples_of(&s), triples, "{name}");
            // No term is left over (which could not be written), and none is missing.
            let terms = triples.keys().flat_map(|[s, _, o, _]| [s, o]);
            let terms: BTreeSet<&str> = terms.map(|t| t.trim_matches(['<', '>'])).collect();
            let nodes = s.nodes();
            assert!(nodes.iter().map(|n| &**n).eq(terms), "{name}: {nodes:?}");
        }
        (Err(conflicts), Err(triples)) => {
            let known = conflicts.iter().map(|c| match c {
                Conflict::Attribute {
                    u, v: Some(v), key, ..
                } => triple(u, key, v),
                about_a_term => panic!("{name}: {about_a_term}"),
            });
            assert_eq!(&known.collect::<BTreeSet<_>>(), triples, "{name}");
        }
        (result, _) => panic!("{name}: {result:?} instead of {expected:?}"),
    }
}

struct Version {
    snapshot: Snapshot,
    triples: Triples,
    parent: Option<usize>,
    merged: Option<usize>,
    /// The versions that this one contains, by their numbers.
    holds: BTreeSet<usize>,
}

#[derive(Default)]
struct History(Vec<Version>);

impl History {
    fn push(&mut self, snapshot: Snapshot, parent: Option<usize>, merged: Option<usize>) {
        let mut holds = BTreeSet::from([self.0.len()]);
        for link in [parent, merged].into_iter().flatten() {
            holds.extend(&self.0[link].holds);
        }
        let triples = triples_of(&snapshot);
        let read = load(&root(true, true), &triples, "read again");
        assert_eq!(nquads(&snapshot), nquads(&read));
        self.0.push(Version {
            triples,
            snapshot,
            parent,
            merged,
            holds,
        });
    }

    /// The common version that contains all the others, if there is one.
    fn base(&self, a: &BTreeSet<usize>, b: &BTreeSet<usize>) -> Option<usize> {
        let common: BTreeSet<usize> = a & b;
        let mut newest = common.iter().rev().copied();
        newest.find(|&v| common.is_subset(&self.0[v].holds))
    }

    /// The commits of version `from` that `onto` does not contain, oldest first.
    fn path(&self, from: usize, onto: usize) -> Vec<usize> {
        let line = std::iter::successors(Some(from), |&v| self.0[v].parent);
        let mut path: Vec<usize> = line.filter(|v| !self.0[onto].holds.contains(v)).collect();
        path.reverse();
        path
    }

    /// What the commits of `path` make of the triples `ours`, which know what `holds` tells, one
    /// after the other. A merge is one of the same version, with what this and its parent know of
    /// it. `None` if one of them starts from several versions.
    fn replay(&self, path: &[usize], ours: &Triples, holds: &BTreeSet<usize>) -> Option<Expected> {
        let (mut ours, mut holds) = (ours.clone(), holds.clone());
        for &v in path {
            let parent = self.0[v].parent.unwrap();
            let (before, after) = match self.0[v].merged {
                Some(merged) => {
                    let theirs = &self.0[merged].holds;
                    let before = self.base(&(&holds | &self.0[parent].holds), theirs)?;
                    holds.extend(theirs);
                    (before, merged)
                }
                None => (parent, v),
            };
            match three_way(&ours, &self.0[before].triples, &self.0[after].triples) {
                Ok(triples) => ours = triples,
                conflicts => return Some(conflicts),
            }
        }
        Some(Ok(ours))
    }
}

/// One of a few triples, some of them more often than others, so that branches meet again on them.
fn any_triple(rng: &mut Rng) -> Triple {
    let subjects = ["<urn:a>", "<urn:a>", "<urn:b>", "<urn:c>"];
    let objects = ["<urn:b>", "\"1\"", "\"1\"", "\"2\""];
    let graphs = ["", "", "", "<urn:g>"];
    let [s, o, g] = [subjects, objects, graphs].map(|terms| *rng.pick(&terms));
    [s, "<urn:p>", o, g].map(str::to_string)
}

/// A commit that adds, takes or annotates a few triples, as an update or as a new release.
fn edit(rng: &mut Rng, on: &Version, message: &str) -> Snapshot {
    let mut triples = on.triples.clone();
    for _ in 0..1 + rng.below(3) {
        let (t, note) = (any_triple(rng), rng.below(3) as i64);
        if triples.contains_key(&t) && rng.below(3) > 0 {
            triples.remove(&t);
        } else {
            triples.insert(t, note);
        }
    }
    let without = |a: &Triples, b: &Triples| -> Triples {
        let changed = a.iter().filter(|(t, n)| b.get(*t) != Some(n));
        changed.map(|(t, n)| (t.clone(), *n)).collect()
    };
    let [gone, new] = [
        without(&on.triples, &triples),
        without(&triples, &on.triples),
    ];
    if gone.values().chain(new.values()).any(|n| *n > 0) || rng.below(2) == 0 {
        return load(&on.snapshot, &triples, message);
    }
    let update = format!(
        "DELETE DATA {{ {} }} ; INSERT DATA {{ {} }}",
        text(&gone),
        text(&new)
    );
    let mut w = on.snapshot.branch();
    sparql::update(&mut w, &update, &UpdateOptions::default()).unwrap();
    w.commit(message)
}

fn random_history(rng: &mut Rng, steps: usize) -> History {
    let mut history = History::default();
    let start: Triples = (0..5).map(|_| (any_triple(rng), 0)).collect();
    history.push(load(&root(true, true), &start, "version 0"), None, None);
    while history.0.len() < steps {
        let n = history.0.len();
        // Mostly recent versions.
        let mut any = || n - 1 - rng.below(n as u64).min(rng.below(n.min(6) as u64)) as usize;
        let (a, b) = (any(), any());
        let message = format!("version {n}");
        match rng.below(8) {
            0..4 => {
                let made = edit(rng, &history.0[a], &message);
                history.push(made, Some(a), None);
            }
            4 => {
                let undone = *rng.pick(&history.0[a].holds.iter().copied().collect::<Vec<_>>());
                let undone = history.0[undone].snapshot.version_id();
                let tip = &history.0[a].snapshot;
                if let Ok(made) = revert_with(tip, undone, &message, Nodes::Implied) {
                    history.push(made, Some(a), None);
                }
            }
            _ => {
                let [ours, theirs] = [a, b].map(|v| &history.0[v].snapshot);
                if let Ok(made) = merge_with(ours, theirs, &message, None, Nodes::Implied) {
                    history.push(made, Some(a), Some(b));
                }
            }
        }
    }
    history
}

/// Two writers start from a common version of `a` and `b`; one publishes `a`, then the other one `b`,
/// first with the versions as they were made and then with a copy that has only the repository.
/// Both do what a rebase does, also without the option.
fn check_publishing(history: &History, [a, b]: [usize; 2], base: usize) {
    let [base, ours, theirs] = [base, a, b].map(|v| &history.0[v].snapshot);
    for nodes in [Nodes::Implied, Nodes::Explicit] {
        let expected = applied(rebase_with(theirs, ours, nodes)).map(|s| s.commit_id());
        for loaded in [false, true] {
            let (dir, mut repo) = Scratch::new();
            let [start, first, second] = [base, ours, theirs].map(|s| repo.store(s).unwrap());
            repo.update_ref("main", Some(start), None).unwrap();
            repo.update_ref("main", Some(first), Some(start)).unwrap();
            let mut theirs = theirs.clone();
            if loaded {
                repo = Repository::open(&dir.0).unwrap();
                theirs = repo.load(second).unwrap();
            }
            let published = repo.publish_with("main", &theirs, Some(start), nodes);
            let published = applied(published).map(|s| s.commit_id());
            assert_eq!(published, expected, "{nodes:?}, loaded: {loaded}");
            let expected = expected.as_ref().unwrap_or(&first);
            assert_eq!(repo.get_ref("main").unwrap().as_ref(), Some(expected));
        }
    }
}

/// A repository that forgets the history before one of the last versions of `tip` keeps the triples
/// of those after it, also where a merge has another base then.
fn check_compacting(history: &History, tip: usize, keep: usize) {
    let (_dir, repo) = Scratch::new();
    let version = &history.0[tip].snapshot;
    repo.publish("main", version, None).unwrap();
    let short = repo.compact_ref("main", keep).unwrap();
    let line = std::iter::successors(Some(tip), |&v| history.0[v].parent);
    let known = short.timeline().into_iter().rev();
    for ((id, ..), v) in known.zip(line) {
        let version = short.ancestor(id).unwrap();
        assert_eq!(triples_of(&version), history.0[v].triples);
        nquads(&version);
    }
}

#[test]
fn versions_of_rdf_are_merged_as_sets_of_triples() {
    let cases = std::env::var("CHRONOGRAPH_PROPTEST_CASES").ok();
    let cases = cases.and_then(|n| n.parse().ok()).unwrap_or(60);
    // Merges, conflicts, terms that go or stay although no side or one has removed them, replays
    // with a merge among them, and histories published by two writers.
    let (mut merges, mut conflicts, mut followed, mut again, mut published) = (0, 0, 0, 0, 0);
    for seed in 0..cases {
        let mut rng = Rng::new(611 + seed);
        let steps = 6 + rng.below(10) as usize;
        let history = random_history(&mut rng, steps);
        let versions = &history.0;
        check_compacting(&history, steps - 1, 1 + rng.below(4) as usize);
        for a in 0..versions.len() {
            for b in 0..versions.len() {
                let name = |what: &str| format!("seed {seed}: {what} of {a} and {b}");
                let [ours, theirs] = [a, b].map(|v| &versions[v]);
                let (one, two) = (&ours.snapshot, &theirs.snapshot);
                let base = history.base(&ours.holds, &theirs.holds);
                assert_eq!(base.is_some(), merge_bases(one, two).unwrap().len() == 1);
                let merged = merge_with(one, two, "", None, Nodes::Implied);
                let all = merge_changes_with(one, two, Nodes::Implied).unwrap();
                assert_eq!(
                    apply(one, &all).map(|s| nquads(&s)),
                    merged.clone().map(|s| nquads(&s))
                );
                merges += 1;
                conflicts += usize::from(merged.is_err());
                if let Some(base) = base {
                    let expected =
                        three_way(&ours.triples, &versions[base].triples, &theirs.triples);
                    let result = applied(merged);
                    if let Ok(s) = &result {
                        let terms =
                            |s: &Snapshot| -> BTreeSet<_> { s.nodes().into_iter().collect() };
                        let [base, one, two] = [&versions[base].snapshot, one, two].map(terms);
                        // What nodes would be if they had a history of their own.
                        let kept = &(&(&one & &two) | &(&one - &base)) | &(&two - &base);
                        followed += usize::from(kept != terms(s));
                    }
                    same(&name("merge"), result, &expected);
                } else {
                    // The order does not matter then, either.
                    let other = applied(merge_with(two, one, "", None, Nodes::Implied));
                    let expected = applied(merged)
                        .map(|s| triples_of(&s))
                        .map_err(|conflicts| {
                            let known = conflicts.iter().map(|c| match c {
                                Conflict::Attribute {
                                    u, v: Some(v), key, ..
                                } => triple(u, key, v),
                                about_a_term => panic!("{about_a_term}"),
                            });
                            known.collect()
                        });
                    same(&name("merge"), other, &expected);
                }

                // The change from one version to another, applied to a third one, or to the first.
                let c = rng.below(versions.len() as u64) as usize;
                let change = diff(one, two).unwrap();
                for on in [a, c] {
                    let expected = three_way(&versions[on].triples, &ours.triples, &theirs.triples);
                    let result = applied(apply(&versions[on].snapshot, &change));
                    same(&name("change"), result, &expected);
                }

                let path = history.path(a, b);
                if let Some(expected) = history.replay(&path, &theirs.triples, &theirs.holds) {
                    let rebased = applied(rebase_with(one, two, Nodes::Implied));
                    same(&name("rebase"), rebased, &expected);
                    again += usize::from(path.iter().any(|v| versions[*v].merged.is_some()));
                }
                // `b` is undone in `a`, or it is corrected: it becomes `c`.
                if let Some(parent) = theirs.parent
                    && ours.holds.contains(&b)
                {
                    let before = &versions[parent].triples;
                    let expected = three_way(&ours.triples, &theirs.triples, before);
                    let result = revert_with(one, two.version_id(), "", Nodes::Implied);
                    same(&name("revert"), applied(result), &expected);
                }
                let line = std::iter::successors(Some(a), |&v| versions[v].parent);
                if line.into_iter().any(|v| v == b) {
                    let correction = diff(two, &versions[c].snapshot).unwrap();
                    let amended =
                        amend_with(one, two.version_id(), &correction, "", Nodes::Implied);
                    let known = &versions[b].holds;
                    if let Some(expected) = history.replay(&path, &versions[c].triples, known) {
                        same(&name("amend"), applied(amended), &expected);
                    }
                }
                let apart = !ours.holds.contains(&b) && !theirs.holds.contains(&a);
                if let Some(base) = base
                    && apart
                    && rng.below(40) == 0
                {
                    check_publishing(&history, [a, b], base);
                    published += 1;
                }
            }
        }
    }
    let seen = (merges, conflicts, followed, again, published);
    eprintln!("merges, conflicts, ...: {seen:?}");
    assert!(conflicts > 150 && followed > 100, "{seen:?}");
    assert!(again > 1000 && published > 20, "{seen:?}");
}
