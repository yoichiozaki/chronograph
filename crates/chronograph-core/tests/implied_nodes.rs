//! Nodes that follow from their edges (`Nodes::Implied`), in every function that applies the
//! three-way rule: small graphs in which one side takes what the other one uses, triples with
//! annotations, and random histories of RDF against a model that knows sets of triples and, for each of
//! them, sets of annotations only.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chronograph_core::rdf::{self, Format, ParseOptions, Prefixes, Term};
use chronograph_core::sparql::{self, UpdateOptions};
use chronograph_core::{
    Attrs, Conflict, Error, Graph, GraphDiff, MergeOptions, Nodes, Repository, Resolution, Result,
    Snapshot, Value, amend_with, diff, merge_bases, merge_changes_with, merge_with, rebase_with,
    revert_with,
};
use common::{ONE_IN, Rng};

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
            (Some(v), None) if g.is_multigraph() => {
                let none = Attrs::new();
                if there {
                    g.set_parallel_edge(u, v, KEY, w, none)
                } else {
                    g.add_parallel_edge(u, v, Some(KEY), w, none).map(drop)
                }
            }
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
    let mut g = if multi {
        Graph::new_multi(directed)
    } else {
        Graph::new(directed)
    };
    g.commit("empty")
}

/// Applies what leads from `base` to `theirs` to `ours`, with everything that can. `commit` makes a
/// version with the content that some words name.
fn every_way(
    empty: &Snapshot,
    words: [&str; 3],
    commit: fn(&Snapshot, &str) -> Snapshot,
) -> [(&'static str, Result<Snapshot>); 8] {
    let [base, ours, theirs] = words;
    let start = commit(empty, base);
    let [a, b] = [ours, theirs].map(|words| commit(&start, words));
    let change = |a, b| diff(a, b).unwrap();
    let undone = commit(&commit(empty, theirs), base);
    let implied = Nodes::Implied;
    let all = merge_changes_with(&a, &b, implied).unwrap();
    let [correction, incoming] = [&a, &b].map(|v| change(&start, v));
    [
        ("merge", merge_with(&a, &b, "", None, implied)),
        ("apply_diff", apply(&a, &incoming)),
        (
            "amend the last version",
            amend_with(&a, a.version_id(), &incoming, "", implied),
        ),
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
                for (name, result) in every_way(&empty, [base, ours, theirs], commit) {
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

/// Nodes without edges and attributes are elements like any others: nobody takes one that no change
/// mentions. But a change that takes the last edge of a node takes the node with it, although `theirs`
/// has kept it.
#[test]
fn nodes_that_stand_alone_stay_as_they_are() {
    let rows = [
        ("a>b", "a>b x", "a>b y", "a>b x y"),
        ("a>b x", "a>b:2 x", "a>b", "a>b:2"),
        ("a>b x", "a>b", "a>b:2 x", "a>b:2"),
        ("a>b x", "a>b", "a>b x>x", "a>b x>x"),
        ("a>b x", "a>b x>x", "a>b", "a>b x>x"),
        ("a>b a>x", "a>b x", "a>b:2 a>x", "a>b:2 x"),
        ("a>b a>x", "a>b:2 a>x", "a>b x", "a>b:2"),
    ];
    for (directed, multi) in [(true, true), (true, false), (false, true), (false, false)] {
        for (base, ours, theirs, both) in rows {
            let ways = every_way(&root(directed, multi), [base, ours, theirs], commit);
            // The correction of `amend` is a change, too, and `ours` is what it is meant to give.
            for (name, result) in ways.into_iter().filter(|(name, _)| *name != "amend") {
                let name = format!("{name}: {base} | {ours} | {theirs} ({directed} {multi})");
                check(&name, applied(result), Ok(both));
            }
        }
    }
}

/// What is in conflict does not count for the nodes that `merge_changes` lists: without it, exactly
/// those come and go.
#[test]
fn conflicts_do_not_count_for_the_nodes_that_come_and_go() {
    /// Six edges with their attributes, and the attributes of three nodes (0: not there).
    type Dice = [[i64; 6]; 3];
    let ends = ["a>a", "a>b", "a>c", "b>b", "b>c", "c>c"];
    let words = |[edges, on_edges, on_nodes]: Dice, multi: bool| {
        let mut words = Vec::new();
        for (i, uv) in ends.into_iter().enumerate().filter(|(i, _)| edges[*i] > 0) {
            words.push(format!("{uv}:{}", edges[i]));
            if on_edges[i] > 0 && !multi {
                words.push(format!("{uv}.k:{}", on_edges[i]));
            }
        }
        let nodes = ["a", "b", "c"].into_iter().zip(on_nodes);
        words.extend(
            nodes
                .filter(|(_, n)| *n > 0)
                .map(|(v, n)| format!("{v}.k:{n}")),
        );
        words.join(" ")
    };
    let mut rng = Rng::new(623);
    let mut seen = BTreeMap::new();
    for case in 0..4_000 {
        let (directed, multi) = (case % 2 == 0, case % 3 == 0);
        let mut roll = |dice: Dice, often: u64| {
            let mut value = |old| match rng.below(often) {
                0 => rng.below(3) as i64,
                _ => old,
            };
            dice.map(|row| row.map(&mut value))
        };
        let base = roll(Dice::default(), 1);
        let [base, ours, theirs] = [base, roll(base, 3), roll(base, 3)].map(|d| words(d, multi));
        let start = commit(&root(directed, multi), &base);
        let [a, b] = [&ours, &theirs].map(|words| commit(&start, words));
        let all = merge_changes_with(&a, &b, Nodes::Implied).unwrap();
        let Err(conflicts) = applied(apply(&a, &all)) else {
            continue;
        };
        let mut rest = GraphDiff {
            added_nodes: Vec::new(),
            removed_nodes: Vec::new(),
            ..all.clone()
        };
        for conflict in &conflicts {
            let (kind, edge) = match conflict {
                Conflict::Edge { u, v, .. } => ("edge", Some((u, v))),
                Conflict::AttributesInUse { u, v: Some(v), .. } => ("in use", Some((u, v))),
                Conflict::MissingAttributeTarget { u, v: Some(v), .. } => ("no edge", Some((u, v))),
                Conflict::Attribute { u, v: Some(v), .. } => ("on an edge", Some((u, v))),
                Conflict::Attribute {
                    u, v: None, key, ..
                } => {
                    let same = |c: &(Arc<str>, Arc<str>, _, _)| **u == *c.0 && **key == *c.1;
                    rest.node_attr_changes.retain(|c| !same(c));
                    ("on a node", None)
                }
                about_a_node => panic!("{about_a_node}"),
            };
            *seen.entry((multi, kind)).or_insert(0) += 1;
            if let Some((u, v)) = edge {
                let other = |a: &Arc<str>, b: &Arc<str>| (&**a, &**b) != (&**u, &**v);
                rest.added_edges.retain(|c| other(&c.0, &c.1));
                rest.removed_edges.retain(|c| other(&c.0, &c.1));
                rest.weight_changes.retain(|c| other(&c.0, &c.1));
                rest.edge_attr_changes.retain(|c| other(&c.0, &c.1));
            }
        }
        let made = diff(&a, &apply(&a, &rest).unwrap()).unwrap();
        assert_eq!(
            [&all.added_nodes, &all.removed_nodes],
            [&made.added_nodes, &made.removed_nodes],
            "{base} | {ours} | {theirs} ({directed} {multi}): {conflicts:?}"
        );
    }
    let simple = seen.iter().filter(|((multi, _), n)| !multi && **n > 50);
    assert_eq!(simple.count(), 5, "{seen:?}");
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

/// What an annotation says, as a number, and which one it is of those that say the same.
type Note = (i64, usize);

/// What a version says about a triple: whether it is asserted, and its annotations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Said {
    asserted: bool,
    notes: BTreeSet<Note>,
}

impl Said {
    /// What the parallel edge of the triple holds: nothing, or the only annotation if there is one.
    fn edge(&self) -> Option<Option<Note>> {
        let only = self.notes.first().filter(|_| self.notes.len() == 1);
        self.asserted.then(|| only.copied())
    }

    fn add(&mut self, says: i64) {
        let copy = self.notes.iter().filter(|(other, _)| *other == says);
        let copy = copy.count();
        self.notes.insert((says, copy));
    }
}

/// The triples that a version says something about.
type Triples = BTreeMap<Triple, Said>;
/// The triples that come out, or those that both sides have changed in different ways.
type Expected = std::result::Result<Triples, BTreeSet<Triple>>;

/// `ours` with what leads from `before` to `after`: whether a triple is asserted, and every annotation
/// by itself. It is a conflict if the parallel edge of a triple holds three different things, unless
/// all three assert the triple and one side still has an annotation of the common version.
fn three_way(ours: &Triples, before: &Triples, after: &Triples) -> Expected {
    settled(ours, before, after, None)
}

/// [`three_way`], where `ours` or the other side wins every conflict: it has said everything about the
/// triple.
fn settled(ours: &Triples, before: &Triples, after: &Triples, wins: Option<bool>) -> Expected {
    let (mut out, mut conflicts) = (ours.clone(), BTreeSet::new());
    let nothing = Said::default();
    for t in before.keys().chain(after.keys()) {
        let of = |triples| -> &Said { BTreeMap::get(triples, t).unwrap_or(&nothing) };
        let [now, old, new] = [ours, before, after].map(of);
        let [x, y, z] = [now, old, new].map(Said::edge);
        let asserted = now.asserted && old.asserted && new.asserted;
        let keeps_one = |side: &Said| !side.notes.is_disjoint(&old.notes);
        if x != y && y != z && x != z && !(asserted && (keeps_one(now) || keeps_one(new))) {
            match wins {
                None => drop(conflicts.insert(t.clone())),
                Some(true) => {}
                Some(false) if *new == nothing => drop(out.remove(t)),
                Some(false) => drop(out.insert(t.clone(), new.clone())),
            }
            continue;
        }
        let gone = &old.notes - &new.notes;
        let come = &new.notes - &old.notes;
        let mut both = Said {
            asserted: if now.asserted == old.asserted {
                new.asserted
            } else {
                now.asserted
            },
            ..Said::default()
        };
        for (says, _) in &(&now.notes - &gone) | &come {
            both.add(says);
        }
        if both == nothing {
            out.remove(t);
        } else {
            out.insert(t.clone(), both);
        }
    }
    if conflicts.is_empty() {
        Ok(out)
    } else {
        Err(conflicts)
    }
}

/// What an annotation says, as Turtle: some have one property, and some have two.
fn note(says: i64) -> String {
    let by = if says % 2 == 0 {
        " ; <urn:by> \"somebody\"@en"
    } else {
        ""
    };
    format!("<urn:note> {says}{by}")
}

/// `what` in the graph of a triple.
fn in_graph([.., g]: &Triple, what: &str) -> String {
    match g.as_str() {
        "" => format!("{what}\n"),
        g => format!("GRAPH {g} {{ {what} }}\n"),
    }
}

/// The triples as TriG, and as SPARQL wants data.
fn text(triples: &Triples) -> String {
    let mut out = String::new();
    for (t, said) in triples {
        let [s, p, o, _] = t;
        let notes = said.notes.iter().map(|(says, _)| note(*says));
        if said.asserted {
            let notes: String = notes.map(|note| format!(" {{| {note} |}}")).collect();
            out += &in_graph(t, &format!("{s} {p} {o}{notes} ."));
        } else {
            for note in notes {
                let reifies = format!("[] <{}> <<( {s} {p} {o} )>>", rdf::RDF_REIFIES);
                out += &in_graph(t, &format!("{reifies} ; {note} ."));
            }
        }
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

/// What a version says about triples, as it is written.
fn triples_of(s: &Snapshot) -> Triples {
    let mut out = Triples::new();
    let mut reifiers: BTreeMap<String, (Option<Triple>, i64)> = BTreeMap::new();
    let document = rdf::to_dataset(s).unwrap();
    for q in document.quads() {
        let g = q.graph().map_or(String::new(), |g| g.to_ntriples());
        let p = q.predicate().as_str();
        let of = |s: &Term, p: &str, o: &Term| -> Triple {
            [
                s.to_ntriples(),
                format!("<{p}>"),
                o.to_ntriples(),
                g.clone(),
            ]
        };
        if !matches!(q.subject(), Term::BlankNode(_)) {
            out.entry(of(q.subject(), p, q.object()))
                .or_default()
                .asserted = true;
            continue;
        }
        let (about, says) = reifiers.entry(q.subject().to_ntriples()).or_default();
        match q.object() {
            Term::Triple(t) if p == rdf::RDF_REIFIES => {
                *about = Some(of(t.subject(), t.predicate().as_str(), t.object()));
            }
            Term::Literal(n) if p == "urn:note" => *says = n.lexical().parse().unwrap(),
            other => assert_eq!(
                (p, other.to_ntriples().as_str()),
                ("urn:by", "\"somebody\"@en")
            ),
        }
    }
    for (about, says) in reifiers.into_values() {
        out.entry(about.unwrap()).or_default().add(says);
    }
    out
}

fn terms(s: &Snapshot) -> BTreeSet<Arc<str>> {
    s.nodes().into_iter().collect()
}

/// The triple of a parallel edge.
fn triple(u: &str, key: &str, v: &str) -> Triple {
    let term = |id: &str| Term::from_node_id(id).unwrap().to_ntriples();
    let (p, g) = key
        .split_once(' ')
        .map_or((key, None), |(p, g)| (p, Some(g)));
    [term(u), term(p), term(v), g.map_or(String::new(), term)]
}

/// What `result` says about triples: what it holds, or those that are in conflict. Nothing is in
/// conflict but triples, and a version is what loading its triples gives.
fn in_triples(name: &str, result: Applied) -> Expected {
    let s = result.map_err(|conflicts| -> BTreeSet<Triple> {
        let triples = conflicts.iter().map(|c| match c {
            Conflict::Attribute {
                u, v: Some(v), key, ..
            } => triple(u, key, v),
            about_a_term => panic!("{name}: {about_a_term}"),
        });
        triples.collect()
    })?;
    let triples = triples_of(&s);
    let read = load(&root(true, true), &triples, "read again");
    let digests = [&s, &read].map(Snapshot::content_digest_hex);
    assert_eq!(digests[0], digests[1], "{name}: {}", nquads(&s));
    Ok(triples)
}

/// A version in which one triple has the annotations that the words number. A first word `-` says that
/// it is not asserted, and `+` that it is, without any others.
fn annotate(on: &Snapshot, words: &str) -> Snapshot {
    let mut said = Said {
        asserted: !words.is_empty() && !words.starts_with('-'),
        ..Said::default()
    };
    let numbers = words.trim_start_matches(['-', '+']).split_whitespace();
    numbers.for_each(|n| said.add(n.parse().unwrap()));
    let triple = ["<urn:s>", "<urn:p>", "<urn:o>", ""].map(str::to_string);
    let all = [(triple, said)].into_iter();
    load(
        on,
        &all.filter(|(_, said)| *said != Said::default()).collect(),
        words,
    )
}

/// An annotation is one thing, whether it is the only one of its triple, which the parallel edge
/// holds, or one of several, which have triples of their own.
#[test]
fn annotations_are_merged_one_by_one_in_every_function() {
    // The common version, two that come of it, and what both together give.
    let rows = [
        // One side takes the only annotation, and the other one adds a second one.
        ("1", "+", "1 2", Ok("2")),
        ("1", "3", "1 2", Ok("2 3")),
        ("1", "1 2", "1 3", Ok("1 2 3")),
        ("1", "3 4", "1 2", Ok("2 3 4")),
        // One of two is left, or none.
        ("1 2", "1", "2", Ok("+")),
        ("1 2", "1", "1 3", Ok("1 3")),
        ("1 2", "1", "3", Ok("3")),
        ("1 2", "+", "1 2 3", Ok("3")),
        ("1 2 3", "1 2", "2 3", Ok("2")),
        // Both add one, the same or others.
        ("+", "1", "1 2", Ok("1 2")),
        ("+", "1 2", "3", Ok("1 2 3")),
        ("", "1", "1", Ok("1")),
        ("", "1 2", "2 3", Ok("1 2 3")),
        // Whether the triple is asserted is something else.
        ("1", "- 1", "", Ok("")),
        ("- 1", "1", "", Ok("+")),
        ("- 1", "1", "- 1 2", Ok("1 2")),
        ("- 1 2", "1 2", "- 2", Ok("2")),
        ("1 2", "- 1 2", "2 3 1", Ok("- 1 2 3")),
        ("1 2", "", "1 2 3", Ok("- 3")),
        // An annotation can be there twice.
        ("1", "1 1", "+", Ok("1")),
        ("1 1", "1", "1 1 2", Ok("1 2")),
        ("1 1", "1", "1", Ok("1")),
        // Both have changed the only annotation, or given the triple its first one, in different ways.
        ("1", "2", "3", Err(())),
        ("1", "+", "2", Err(())),
        ("+", "1", "2", Err(())),
        ("", "1", "2", Err(())),
        ("1", "2", "3 4", Err(())),
        ("1 2", "3", "4", Err(())),
        // One side has taken the triple whose only annotation the other one has changed.
        ("1", "", "2", Err(())),
        ("1", "", "1 2", Err(())),
    ];
    let empty = root(true, true);
    for (base, one, two, both) in rows {
        for [ours, theirs] in [[one, two], [two, one]] {
            for (name, result) in every_way(&empty, [base, ours, theirs], annotate) {
                let name = format!("{name}: {base:?} | {ours:?} | {theirs:?}");
                let result = in_triples(&name, applied(result));
                let expected = both.map(|words| triples_of(&annotate(&empty, words)));
                assert_eq!(
                    result.map_err(|in_conflict| assert_eq!(in_conflict.len(), 1)),
                    expected,
                    "{name}"
                );
            }
        }
    }
}

/// Two versions have been merged into each other, and both sides go on from one of the two merges. They
/// start from what these say, also if that is in an edge or in triples where neither of the two
/// versions had it.
#[test]
fn both_sides_of_crossed_merges_start_from_what_they_have_merged() {
    // The common version, two that come of it, and what both together give. Then what each side makes
    // of that, and what comes out.
    let rows = [
        // The only annotation that is left moves into the edge.
        (["1", "1 2", "+"], "2", ["", "2"], Ok("")),
        (["1", "1 2", "+"], "2", ["- 2", "2"], Ok("- 2")),
        (["", "- 1", "+"], "1", ["", "1"], Ok("")),
        (["", "- 1", "+"], "1", ["+", "1 2"], Ok("2")),
        // It moves out, because there is another one.
        (["- 1", "1", "- 1 2"], "1 2", ["", "1 2"], Ok("")),
        (["- 1", "1", "- 1 2"], "1 2", ["- 1 2", "1 2"], Ok("- 1 2")),
        (["- 1", "1", "- 1 2"], "1 2", ["1", "2"], Ok("+")),
        // The second one of two that say the same is left.
        (["1", "1 1", "+"], "1", ["+", "1"], Ok("+")),
        // Both have changed what is in the edge, in different ways.
        (["", "- 1", "+"], "1", ["+", "2"], Err(())),
        (["1", "1 2", "+"], "2", ["", "3"], Err(())),
    ];
    let empty = root(true, true);
    let words = |words| triples_of(&annotate(&empty, words));
    let merge = |a: &Snapshot, b: &Snapshot| merge_with(a, b, "", None, Nodes::Implied);
    for ([base, x, y], both, sides, expected) in rows {
        let name = format!("{base:?} | {x:?} | {y:?}, and then {sides:?}");
        let base = annotate(&empty, base);
        let [x, y] = [x, y].map(|words| annotate(&base, words));
        let merged = [(&x, &y), (&y, &x)].map(|(a, b)| merge(a, b).unwrap());
        assert_eq!(
            merged.each_ref().map(triples_of),
            [words(both), words(both)]
        );
        // Of the two merges, or of one of them.
        for [m, n] in [[0, 1], [1, 0], [0, 0]] {
            let [one, two] =
                [(m, sides[0]), (n, sides[1])].map(|(v, words)| annotate(&merged[v], words));
            for (ours, theirs) in [(&one, &two), (&two, &one)] {
                let result = in_triples(&name, applied(merge(ours, theirs)));
                let result = result.map_err(|in_conflict| assert_eq!(in_conflict.len(), 1));
                assert_eq!(result, expected.map(words), "{name}");
            }
        }
    }
}

/// Both have merged three versions, one after the other, and say the same. All at once, they would say
/// something else, because one of them has taken what another one has added, too. Then the commits
/// tell who has changed it since: only one side has asserted the triple, and only one has annotated it.
#[test]
fn the_commits_tell_which_side_has_changed_what_both_have_merged() {
    let empty = root(true, true);
    let merge = |a: &Snapshot, b: &Snapshot| merge_with(a, b, "", None, Nodes::Implied).unwrap();
    let words = |words| triples_of(&annotate(&empty, words));
    let base = annotate(&empty, "");
    let [first, second] = [(); 2].map(|()| annotate(&base, "+"));
    let third = annotate(&annotate(&second, "1"), "- 1");
    let merged = [(); 2].map(|()| merge(&merge(&first, &second), &third));
    assert_eq!(
        merged.each_ref().map(triples_of),
        [words("- 1"), words("- 1")]
    );
    let [one, two] =
        [(&merged[0], "1"), (&merged[1], "- 1 2")].map(|(v, words)| annotate(v, words));
    for (ours, theirs) in [(&one, &two), (&two, &one)] {
        assert_eq!(triples_of(&merge(ours, theirs)), words("1 2"));
    }
}

/// Both have merged without the option, by which a deleted annotation comes back. That is what they start
/// from then, and not what the merges would have been with it.
#[test]
fn both_sides_of_crossed_merges_start_from_these_whatever_their_rule() {
    let empty = root(true, true);
    let base = annotate(&empty, "1");
    let [x, y] = ["+", "1 2"].map(|words| annotate(&base, words));
    let merged = [(&x, &y), (&y, &x)].map(|(a, b)| merge_with(a, b, "", None, Nodes::Explicit));
    let merged = merged.map(|made| made.unwrap());
    let words = |words| triples_of(&annotate(&empty, words));
    assert_eq!(
        merged.each_ref().map(triples_of),
        [words("1 2"), words("1 2")]
    );
    let [one, two] =
        [(&merged[0], "2"), (&merged[1], "1 2 3")].map(|(v, words)| annotate(v, words));
    for (ours, theirs) in [(&one, &two), (&two, &one)] {
        let result = applied(merge_with(ours, theirs, "", None, Nodes::Implied));
        assert_eq!(
            in_triples("after a merge without the option", result),
            Ok(words("2 3"))
        );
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
        let triples = in_triples("a version", Ok(snapshot.clone())).unwrap();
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

    /// What both sides have merged, if there are several best common versions, and each side begins at
    /// a merge of these and of nothing else.
    fn merged_by_both(&self, a: &BTreeSet<usize>, b: &BTreeSet<usize>) -> Option<&Triples> {
        let common: BTreeSet<usize> = a & b;
        let begins = |side: &BTreeSet<usize>| {
            side.difference(&common).copied().find(|&v| {
                let holds = &self.0[v].holds;
                common.is_subset(holds)
                    && holds.len() == common.len() + 1
                    && self.0[v].merged.is_some()
            })
        };
        let (one, two) = (begins(a)?, begins(b)?);
        assert_eq!(self.0[one].triples, self.0[two].triples);
        Some(&self.0[one].triples)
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
    let mut update = String::new();
    for _ in 0..1 + rng.below(3) {
        let (t, says) = (any_triple(rng), 1 + rng.below(3) as i64);
        let said = triples.entry(t.clone()).or_default();
        let [s, p, o, _] = &t;
        let reifies = format!("<{}> <<( {s} {p} {o} )>>", rdf::RDF_REIFIES);
        let data = |verb: &str, what: &str| format!("{verb} DATA {{ {} }} ;\n", in_graph(&t, what));
        let take = |which: &str| {
            let all = in_graph(&t, &format!("?r {reifies} ; ?p ?o{which}"));
            format!(
                "DELETE {{ {} }} WHERE {{ {all} }} ;\n",
                in_graph(&t, "?r ?p ?o")
            )
        };
        match rng.below(8) {
            0..2 => {
                said.asserted = !said.asserted;
                let verb = if said.asserted { "INSERT" } else { "DELETE" };
                update += &data(verb, &format!("{s} {p} {o}"));
            }
            2 => {
                *said = Said::default();
                update += &(take("") + &data("DELETE", &format!("{s} {p} {o}")));
            }
            3..5 if !said.notes.is_empty() => {
                let says = rng
                    .pick(&said.notes.iter().map(|n| n.0).collect::<Vec<_>>())
                    .to_owned();
                said.notes.retain(|n| n.0 != says);
                update += &take(&format!(" ; <urn:note> {says}"));
            }
            5 => {
                (said.asserted, said.notes) = (true, BTreeSet::from([(says, 0)]));
                let new = format!("{s} {p} {o} {{| {} |}}", note(says));
                update += &(take("") + &data("INSERT", &new));
            }
            _ => {
                said.add(says);
                update += &data("INSERT", &format!("[] {reifies} ; {}", note(says)));
            }
        }
    }
    triples.retain(|_, said| *said != Said::default());
    if rng.below(2) == 0 {
        return load(&on.snapshot, &triples, message);
    }
    let mut w = on.snapshot.branch();
    sparql::update(&mut w, &update, &UpdateOptions::default()).unwrap();
    let made = w.commit(message);
    assert_eq!(triples_of(&made), triples, "{update}");
    made
}

fn random_history(rng: &mut Rng, steps: usize) -> History {
    let mut history = History::default();
    let mut start: Triples = (0..5).map(|_| (any_triple(rng), Said::default())).collect();
    for (i, said) in start.values_mut().enumerate() {
        said.asserted = true;
        (0..i % 3).for_each(|i| said.add(i as i64));
    }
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
                // Often each of the two merges the other one.
                for (a, b) in [(a, b), (b, a)].into_iter().take(1 + rng.below(2) as usize) {
                    let message = format!("version {}", history.0.len());
                    let [ours, theirs] = [a, b].map(|v| &history.0[v].snapshot);
                    if let Ok(made) = merge_with(ours, theirs, &message, None, Nodes::Implied) {
                        history.push(made, Some(a), Some(b));
                    }
                }
            }
        }
    }
    history
}

/// What the random histories have met.
#[derive(Debug, Default)]
struct Seen {
    merges: usize,
    conflicts: usize,
    /// Conflicts that a rule has settled, once for each side.
    settled: usize,
    /// Merges of versions that begin at crossed merges, and those among them with different triples.
    crossed: [usize; 2],
    /// Merges in which a term goes that no side has removed, or stays although one has.
    followed: usize,
    /// Rebases with a merge among the commits.
    again: usize,
    published: usize,
}

impl History {
    fn check_merge(&self, [a, b]: [usize; 2], seen: &mut Seen) {
        let name = format!("merge of {b} into {a}");
        let [ours, theirs] = [a, b].map(|v| &self.0[v]);
        let [one, two] = [ours, theirs].map(|v| &v.snapshot);
        let merged = merge_with(one, two, "", None, Nodes::Implied);
        let changes = merge_changes_with(one, two, Nodes::Implied).unwrap();
        assert_eq!(
            apply(one, &changes).map(|s| nquads(&s)),
            merged.clone().map(|s| nquads(&s))
        );
        seen.merges += 1;
        seen.conflicts += usize::from(merged.is_err());
        let base = self.base(&ours.holds, &theirs.holds);
        assert_eq!(base.is_some(), merge_bases(one, two).unwrap().len() == 1);
        let expected = if let Some(base) = base.map(|v| &self.0[v]) {
            if let Ok(s) = &merged {
                assert_eq!(diff(one, s).as_ref(), Ok(&changes));
                let [base, one, two] = [&base.snapshot, one, two].map(terms);
                let by_themselves = &(&(&one & &two) | &(&one - &base)) | &(&two - &base);
                seen.followed += usize::from(terms(s) != by_themselves);
            }
            if merged.is_err() {
                for (resolution, wins) in [(Resolution::Ours, true), (Resolution::Theirs, false)] {
                    let rule = MergeOptions::from(Nodes::Implied).with_resolution(resolution);
                    let made = applied(merge_with(one, two, "", None, rule));
                    let triples = [&ours.triples, &base.triples, &theirs.triples];
                    let expected = settled(triples[0], triples[1], triples[2], Some(wins));
                    assert_eq!(in_triples(&name, made), expected, "{name}, ours: {wins}");
                }
                seen.settled += 1;
            }
            three_way(&ours.triples, &base.triples, &theirs.triples)
        } else if let Some(base) = self.merged_by_both(&ours.holds, &theirs.holds) {
            seen.crossed[0] += 1;
            seen.crossed[1] += usize::from(ours.triples != theirs.triples);
            three_way(&ours.triples, base, &theirs.triples)
        } else {
            // The unit tests know what it is. At least it is the same the other way round.
            let other = merge_with(two, one, "", None, Nodes::Implied);
            in_triples(&name, applied(other))
        };
        assert_eq!(in_triples(&name, applied(merged)), expected, "{name}");
    }

    /// The change from `a` to `b`, applied to `a` and to `c`.
    fn check_change(&self, [a, b, c]: [usize; 3]) {
        let [ours, theirs] = [a, b].map(|v| &self.0[v]);
        let change = diff(&ours.snapshot, &theirs.snapshot).unwrap();
        for on in [a, c] {
            let name = format!("change from {a} to {b} on {on}");
            let result = applied(apply(&self.0[on].snapshot, &change));
            let expected = three_way(&self.0[on].triples, &ours.triples, &theirs.triples);
            assert_eq!(in_triples(&name, result), expected, "{name}");
        }
    }

    /// `a` rebased onto `b`; and if `a` contains `b`, `b` undone in `a`, and corrected: it becomes `c`.
    fn check_replays(&self, [a, b, c]: [usize; 3], seen: &mut Seen) {
        let [tip, other] = [a, b].map(|v| &self.0[v]);
        let id = other.snapshot.version_id();
        let path = self.path(a, b);
        if let Some(expected) = self.replay(&path, &other.triples, &other.holds) {
            let name = format!("rebase of {a} onto {b}");
            let result = rebase_with(&tip.snapshot, &other.snapshot, Nodes::Implied);
            assert_eq!(in_triples(&name, applied(result)), expected, "{name}");
            seen.again += usize::from(path.iter().any(|v| self.0[*v].merged.is_some()));
        }
        if let Some(parent) = other.parent
            && tip.holds.contains(&b)
        {
            let name = format!("{b} undone in {a}");
            let result = revert_with(&tip.snapshot, id, "", Nodes::Implied);
            let expected = three_way(&tip.triples, &other.triples, &self.0[parent].triples);
            assert_eq!(in_triples(&name, applied(result)), expected, "{name}");
        }
        let mut line = std::iter::successors(Some(a), |&v| self.0[v].parent);
        if line.any(|v| v == b)
            && let Some(expected) = self.replay(&path, &self.0[c].triples, &other.holds)
        {
            let name = format!("{b} corrected in {a}");
            let correction = diff(&other.snapshot, &self.0[c].snapshot).unwrap();
            let result = amend_with(&tip.snapshot, id, &correction, "", Nodes::Implied);
            assert_eq!(in_triples(&name, applied(result)), expected, "{name}");
        }
    }

    /// Two writers start from a common version of `a` and `b`; one publishes `a`, then the other one
    /// `b`, first as it was made and then as loaded from the repository. Both do what a rebase does, also
    /// without the option.
    fn check_publishing(&self, [a, b]: [usize; 2]) -> bool {
        let [ours, theirs] = [a, b].map(|v| &self.0[v]);
        let base = self.base(&ours.holds, &theirs.holds);
        let Some(base) = base.filter(|v| ![a, b].contains(v)) else {
            return false;
        };
        let [base, ours, theirs] = [base, a, b].map(|v| &self.0[v].snapshot);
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
        true
    }

    /// A repository that forgets the history before one of the last versions of `tip` keeps the triples
    /// of those after it, also where a merge has another base then.
    fn check_compacting(&self, tip: usize, keep: usize) {
        let (_dir, repo) = Scratch::new();
        repo.publish("main", &self.0[tip].snapshot, None).unwrap();
        let short = repo.compact_ref("main", keep).unwrap();
        let line = std::iter::successors(Some(tip), |&v| self.0[v].parent);
        for ((id, ..), v) in short.timeline().into_iter().rev().zip(line) {
            let kept = in_triples("compacted", Ok(short.ancestor(id).unwrap()));
            assert_eq!(kept.as_ref(), Ok(&self.0[v].triples));
        }
    }
}

#[test]
fn versions_of_rdf_are_merged_as_sets_of_triples() {
    let cases = std::env::var("CHRONOGRAPH_PROPTEST_CASES").ok();
    let cases = cases.and_then(|n| n.parse().ok());
    let cases = cases.unwrap_or(60 / ONE_IN as u64);
    let mut seen = Seen::default();
    for seed in 0..cases {
        let mut rng = Rng::new(611 + seed);
        let steps = 6 + rng.below(10) as usize;
        let history = random_history(&mut rng, steps);
        history.check_compacting(steps - 1, 1 + rng.below(4) as usize);
        let pairs = (0..steps).flat_map(|a| (0..steps).map(move |b| [a, b]));
        for [a, b] in pairs {
            let c = rng.below(steps as u64) as usize;
            history.check_merge([a, b], &mut seen);
            history.check_change([a, b, c]);
            history.check_replays([a, b, c], &mut seen);
            if rng.below(40) == 0 && history.check_publishing([a, b]) {
                seen.published += 1;
            }
        }
    }
    eprintln!("{seen:?}");
    let least = [50, 100, 1000, 20].map(|n| n / ONE_IN);
    let found = [seen.conflicts, seen.followed, seen.again, seen.published];
    assert!(found.iter().zip(least).all(|(n, m)| *n > m), "{seen:?}");
}
