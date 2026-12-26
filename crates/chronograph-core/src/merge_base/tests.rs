//! Merges against their definition, on random histories; and the work that they take.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::graph::{Merging, work};
use crate::version::VERSIONS_SEARCHED;
use crate::*;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

/// How often a random test runs, `CHRONOGRAPH_PROPTEST_CASES` times in a campaign.
fn cases(default: u64) -> u64 {
    let given = std::env::var("CHRONOGRAPH_PROPTEST_CASES").ok();
    given.and_then(|n| n.parse().ok()).unwrap_or(default)
}

/// What a version gives a value to: a node `(n, None, None)`, the weight of an edge
/// `(u, Some(v), None)`, an attribute of either (with its key). Parallel edges are attributes, and
/// the weights of a multigraph's edges follow from them and are left out.
type Element = (String, Option<String>, Option<String>);
type Content = BTreeMap<Element, Value>;

fn weight(w: u64) -> Value {
    Value::Int(w as i64)
}

fn content(s: &Snapshot) -> Content {
    let mut out = Content::new();
    for n in s.nodes() {
        out.insert((n.to_string(), None, None), Value::Bool(true));
        for (k, value) in s.node_attrs(&n).unwrap().iter() {
            out.insert((n.to_string(), None, Some(k.to_string())), value.clone());
        }
    }
    for (u, v, w) in s.edges() {
        let element = |k: Option<&str>| (u.to_string(), Some(v.to_string()), k.map(str::to_string));
        if !s.is_multigraph() {
            out.insert(element(None), weight(w));
        }
        for (k, value) in s.edge_attrs(&u, &v).unwrap().iter() {
            out.insert(element(Some(k)), value.clone());
        }
    }
    out
}

type Change = (Option<Value>, Option<Value>);

fn changes(d: &GraphDiff, multi: bool) -> BTreeMap<Element, Change> {
    let there = || Some(Value::Bool(true));
    let mut out = BTreeMap::new();
    let mut put = |u: &str, v: Option<&str>, k: Option<&str>, change: Change| {
        let element = (u.into(), v.map(str::to_string), k.map(str::to_string));
        assert!(out.insert(element, change).is_none(), "listed twice: {d:?}");
    };
    d.added_nodes
        .iter()
        .for_each(|n| put(n, None, None, (None, there())));
    d.removed_nodes
        .iter()
        .for_each(|n| put(n, None, None, (there(), None)));
    if !multi {
        for (u, v, w) in &d.added_edges {
            put(u, Some(v), None, (None, Some(weight(*w))));
        }
        for (u, v, w) in &d.removed_edges {
            put(u, Some(v), None, (Some(weight(*w)), None));
        }
        for (u, v, a, b) in &d.weight_changes {
            put(u, Some(v), None, (Some(weight(*a)), Some(weight(*b))));
        }
    }
    for (n, k, a, b) in &d.node_attr_changes {
        put(n, None, Some(k), (a.clone(), b.clone()));
    }
    for (u, v, k, a, b) in &d.edge_attr_changes {
        put(u, Some(v), Some(k), (a.clone(), b.clone()));
    }
    out
}

struct Made {
    version: Snapshot,
    content: Content,
    parent: Option<usize>,
    merged: Option<usize>,
    /// The versions that this one contains, by their numbers.
    holds: BTreeSet<usize>,
}

#[derive(Default)]
struct History(Vec<Made>);

/// What a merge should do.
struct Outcome {
    /// The elements that theirs has changed since their base, with the base.
    changed: BTreeMap<Element, Change>,
    /// The elements without a base that differ.
    baseless: BTreeSet<Element>,
    conflicts: BTreeSet<Element>,
    content: Content,
}

impl History {
    fn push(&mut self, version: Snapshot, parent: Option<usize>, merged: Option<usize>) {
        let mut holds = BTreeSet::from([self.0.len()]);
        for link in [parent, merged].into_iter().flatten() {
            holds.extend(&self.0[link].holds);
        }
        self.0.push(Made {
            content: content(&version),
            version,
            parent,
            merged,
            holds,
        });
    }

    /// The common versions that no other one contains, newest first.
    fn best(&self, a: &BTreeSet<usize>, b: &BTreeSet<usize>) -> Vec<usize> {
        let common: Vec<usize> = a.intersection(b).copied().collect();
        let behind = |v: usize| {
            common
                .iter()
                .any(|&w| w != v && self.0[w].holds.contains(&v))
        };
        common
            .iter()
            .rev()
            .copied()
            .filter(|&v| !behind(v))
            .collect()
    }

    /// What a merge of `versions` makes of `x`, `None` if that is a conflict.
    fn base(&self, versions: &[usize], x: &Element) -> Option<Option<Value>> {
        let value = |v: usize| self.0[v].content.get(x).cloned();
        let outdated = |u: usize| {
            versions.iter().any(|&v| {
                let best = || self.best(&self.0[u].holds, &self.0[v].holds);
                value(u) != value(v) && self.base(&best(), x) == Some(value(u))
            })
        };
        let mut current: Vec<_> = versions
            .iter()
            .filter(|&&v| !outdated(v))
            .map(|&v| value(v))
            .collect();
        current.dedup();
        if current.len() == 1 {
            current.pop()
        } else {
            None
        }
    }

    /// Merges version `b` into a version with `ours` that contains `holds`.
    fn merge(&self, ours: &Content, holds: &BTreeSet<usize>, b: usize) -> Outcome {
        let theirs = &self.0[b].content;
        let best = self.best(holds, &self.0[b].holds);
        let mut out = Outcome {
            changed: BTreeMap::new(),
            baseless: BTreeSet::new(),
            conflicts: BTreeSet::new(),
            content: ours.clone(),
        };
        let all = best
            .iter()
            .map(|&v| &self.0[v].content)
            .chain([ours, theirs]);
        let elements: BTreeSet<&Element> = all.flat_map(BTreeMap::keys).collect();
        for x in elements {
            let (o, t) = (ours.get(x).cloned(), theirs.get(x).cloned());
            let base = self.base(&best, x);
            match &base {
                Some(z) if *z != t => {
                    out.changed.insert(x.clone(), (z.clone(), t.clone()));
                }
                None if o != t => {
                    out.baseless.insert(x.clone());
                }
                _ => {}
            }
            if o == t || base.as_ref() == Some(&t) {
                continue;
            }
            if base.as_ref() != Some(&o) {
                out.conflicts.insert(x.clone());
            } else if let Some(t) = t {
                out.content.insert(x.clone(), t);
            } else {
                out.content.remove(x);
            }
        }
        out
    }
}

/// The element that has a value of its own on each side of a conflict.
fn element(c: &Conflict) -> Option<Element> {
    match c {
        Conflict::Edge { u, v, .. } => Some((u.clone(), Some(v.clone()), None)),
        Conflict::Attribute { u, v, key, .. } => Some((u.clone(), v.clone(), Some(key.clone()))),
        _ => None,
    }
}

/// Whether every edge has its nodes and every attribute its node or edge.
fn is_valid(content: &Content, multi: bool) -> bool {
    let has = |u: &String, v: Option<&String>| content.contains_key(&(u.clone(), v.cloned(), None));
    content.keys().all(|(u, v, k)| {
        let ends = has(u, None) && v.as_ref().is_none_or(|v| has(v, None));
        ends && (k.is_none() || multi || has(u, v.as_ref()))
    })
}

/// A random edit of a workspace, if it is possible there. Most of them change one of a few elements,
/// so that branches meet again on them.
fn edit(rng: &mut Rng, g: &mut Graph) {
    let ids = ["a", "b", "c"];
    let (mut u, mut v, mut k) = (rng.pick(&ids), rng.pick(&ids), rng.pick(&["k", "l"]));
    let mut kind = rng.below(10);
    if rng.below(4) > 0 {
        (u, v, k) = ("a", "b", "k");
        kind = [2, 5, 5, 6, 8, 9][rng.below(6) as usize];
    }
    let value = Value::Int(rng.below(5) as i64);
    let _ = match (kind, g.is_multigraph()) {
        (0, _) => g.add_node(u),
        (1, _) => g.remove_node(u),
        (2..4, _) => g.set_node_attr(u, k, value),
        (4, _) => g.remove_node_attr(u, k),
        (5..8, true) => {
            let w = rng.below(5);
            let new = g.add_parallel_edge(u, v, Some(k), w, [("n", Value::Int(1))]);
            new.map(drop)
                .or_else(|_| g.set_parallel_edge(u, v, k, w, [("n", Value::Int(2))]))
        }
        (_, true) => g.remove_parallel_edge(u, v, k),
        (5..7, false) => {
            let w = rng.below(5);
            g.add_edge(u, v, w).or_else(|_| g.set_weight(u, v, w))
        }
        (7, false) => g.remove_edge(u, v),
        (_, false) => g.set_edge_attr(u, v, k, value),
    };
}

/// A history of about `steps` versions: commits, reverts of what the version contains, merges of
/// any two versions (also back and forth, and of merges), branches with merges that are rebased and,
/// if `foreign`, merges that keep anything of their two sides.
fn random_history(rng: &mut Rng, steps: usize, multi: bool, foreign: bool) -> History {
    let directed = rng.below(2) == 0;
    let mut g = if multi {
        Graph::new_multi(directed)
    } else {
        Graph::new(directed)
    };
    g.add_nodes(["a", "b"]).unwrap();
    let mut history = History::default();
    history.push(g.commit("root"), None, None);
    while history.0.len() < steps {
        let n = history.0.len() as u64;
        // Mostly recent versions, so that the histories get deep.
        let mut any = || (n - 1 - rng.below(n).min(rng.below(n.min(7)))) as usize;
        let (from, other) = (any(), any());
        let (ours, theirs) = (
            history.0[from].version.clone(),
            history.0[other].version.clone(),
        );
        match rng.below(12) {
            0..4 => {
                let mut w = ours.branch();
                (0..1 + rng.below(3)).for_each(|_| edit(rng, &mut w));
                history.push(w.commit("commit"), Some(from), None);
            }
            4..6 => {
                let held: Vec<usize> = history.0[from].holds.iter().copied().collect();
                let undone = held[rng.below(held.len() as u64) as usize];
                if let Ok(s) = revert(&ours, history.0[undone].version.version_id(), "undo") {
                    history.push(s, Some(from), None);
                }
            }
            6 => history.rebase(from, other),
            // Two versions merge each other.
            8..10 => {
                history.meet(from, other);
                history.meet(other, from);
            }
            7 if foreign => {
                let mut w = ours.branch();
                (0..rng.below(3)).for_each(|_| edit(rng, &mut w));
                w.merging = Some(Merging {
                    version: theirs.inner.meta.clone(),
                    explained: false,
                });
                history.push(w.commit("foreign"), Some(from), Some(other));
            }
            _ => {
                if let Ok(s) = merge(&ours, &theirs, "merge") {
                    history.push(s, Some(from), Some(other));
                }
            }
        }
    }
    history
}

impl History {
    /// Merges version `b` into version `a`, which takes over the values of `b` first where the two
    /// conflict.
    fn meet(&mut self, mut a: usize, b: usize) {
        let mut ours = self.0[a].version.clone();
        let theirs = self.0[b].version.clone();
        if let Err(Error::MergeConflict(conflicts)) = merge(&ours, &theirs, "") {
            let elements: BTreeSet<Element> = conflicts.iter().filter_map(element).collect();
            let has = |u: &str, v: Option<&str>, k: Option<&str>| {
                elements.contains(&(u.into(), v.map(str::to_string), k.map(str::to_string)))
            };
            let mut d = diff(&ours, &theirs).unwrap();
            d.added_nodes.clear();
            d.removed_nodes.clear();
            d.added_edges.retain(|(u, v, _)| has(u, Some(v), None));
            d.removed_edges.retain(|(u, v, _)| has(u, Some(v), None));
            d.weight_changes.retain(|(u, v, ..)| has(u, Some(v), None));
            d.node_attr_changes
                .retain(|(n, k, ..)| has(n, None, Some(k)));
            d.edge_attr_changes
                .retain(|(u, v, k, ..)| has(u, Some(v), Some(k)));
            let mut w = ours.branch();
            if w.apply_diff(&d).is_err() {
                return;
            }
            ours = w.commit("take theirs");
            self.push(ours.clone(), Some(a), None);
            a = self.0.len() - 1;
        }
        if let Ok(merged) = merge(&ours, &theirs, "meet") {
            self.push(merged, Some(a), Some(b));
        }
    }

    /// Rebases version `from` onto version `onto`, and checks that against its definition: what
    /// `onto` does not contain is made again, a commit with its own changes, and a merge as one
    /// that knows of the merged version what the new and the old parent know.
    fn rebase(&mut self, from: usize, onto: usize) {
        let line = |v: usize| std::iter::successors(Some(v), |&v| self.0[v].parent);
        let known = &self.0[onto].holds;
        let mut path: Vec<usize> = line(from).filter(|v| !known.contains(v)).collect();
        path.reverse();
        let depth = line(onto).count();
        let result = rebase(&self.0[from].version, &self.0[onto].version);
        let (mut ours, mut holds) = (self.0[onto].content.clone(), known.clone());
        let mut expected = Vec::new();
        for &v in &path {
            let parent = self.0[v].parent.unwrap();
            let outcome = match self.0[v].merged {
                Some(merged) => {
                    let mut both = holds.clone();
                    both.extend(&self.0[parent].holds);
                    let outcome = self.merge(&ours, &both, merged);
                    holds.extend(&self.0[merged].holds);
                    outcome
                }
                // The changes of a commit are those since its parent.
                None => self.merge(&ours, &self.0[parent].holds, v),
            };
            let valid = is_valid(&outcome.content, self.0[0].version.is_multigraph());
            if !outcome.conflicts.is_empty() || !valid {
                let id = self.0[v].version.version_id().to_string();
                let error = result.unwrap_err();
                assert!(matches!(&error, Error::ReplayConflict { version, .. } if *version == id));
                return;
            }
            ours = outcome.content;
            expected.push(ours.clone());
        }
        let tip = result.unwrap();
        let new = tip.timeline().split_off(depth);
        assert_eq!(new.len(), path.len());
        let mut parent = onto;
        for ((&(id, ..), v), expected) in new.iter().zip(path).zip(expected) {
            self.push(tip.ancestor(id).unwrap(), Some(parent), self.0[v].merged);
            parent = self.0.len() - 1;
            assert_eq!(self.0[parent].content, expected);
        }
    }

    /// Checks the merge of version `b` into `a`, given as snapshots of one lineage.
    fn check(&self, a: usize, b: usize, ours: &Snapshot, theirs: &Snapshot) -> [bool; 3] {
        let context = format!("merge of {b} into {a}");
        let multi = ours.is_multigraph();
        let best = self.best(&self.0[a].holds, &self.0[b].holds);
        let outcome = self.merge(&self.0[a].content, &self.0[a].holds, b);
        let d = merge_changes(ours, theirs).unwrap();
        let mut listed = changes(&d, multi);
        for x in &outcome.baseless {
            let (before, after) = listed
                .remove(x)
                .unwrap_or_else(|| panic!("{context}: {x:?}"));
            let (o, t) = (self.0[a].content.get(x), self.0[b].content.get(x));
            assert!(after.as_ref() == t && before.as_ref() != o && before.as_ref() != t);
        }
        assert_eq!(listed, outcome.changed, "{context}");

        let mut w = ours.branch();
        let applied = w.apply_diff(&d).map(|()| content(&w.commit("applied")));
        let merged = merge(ours, theirs, "merge");
        assert_eq!(merged.as_ref().map(content).map_err(Clone::clone), applied);
        let conflicts = match &merged {
            Ok(merged) => {
                assert_eq!(content(merged), outcome.content, "{context}");
                assert!(is_valid(&outcome.content, multi) && outcome.conflicts.is_empty());
                return [best.len() > 1, false, false];
            }
            Err(Error::MergeConflict(conflicts)) => conflicts,
            Err(e) => panic!("{context}: {e}"),
        };
        let mut found = BTreeSet::new();
        for c in conflicts {
            let base = match c {
                Conflict::Edge { base, .. } => base.map(weight),
                Conflict::Attribute { base, .. } => base.clone(),
                _ => continue,
            };
            let x = element(c).unwrap();
            let expected = outcome.changed.get(&x);
            assert!(
                expected.is_none_or(|(before, _)| *before == base),
                "{context}: {c}"
            );
            assert!(found.insert(x));
        }
        assert_eq!(found, outcome.conflicts, "{context}");
        assert!(
            !found.is_empty() || !is_valid(&outcome.content, multi),
            "{context}"
        );
        [best.len() > 1, true, !outcome.baseless.is_empty()]
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("chronograph-merge-base-{}-{n}", std::process::id());
        TempDir(std::env::temp_dir().join(name))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The history as a repository sees it: versions with the same commit are one.
fn stored(history: &History, repo: &Repository) -> (History, Vec<CommitId>) {
    let (mut out, mut ids, mut number) = (History::default(), Vec::new(), Vec::new());
    for made in &history.0 {
        let id = repo.store(&made.version).unwrap();
        let known = ids.iter().position(|&known| known == id);
        number.push(known.unwrap_or(ids.len()));
        if known.is_none() {
            let link = |v: Option<usize>| v.map(|v| number[v]);
            out.push(made.version.clone(), link(made.parent), link(made.merged));
            ids.push(id);
        }
    }
    (out, ids)
}

#[test]
fn merges_equal_their_definition() {
    let (mut counts, mut unexplained) = ([0; 4], 0);
    for seed in 0..cases(160) {
        let mut rng = Rng(462 + seed);
        let (multi, foreign) = (seed % 3 == 0, seed % 4 == 0);
        let steps = 8 + rng.below(14) as usize;
        let history = random_history(&mut rng, steps, multi, foreign);
        let mut check = |history: &History, versions: &[Snapshot], every: u64| {
            for (a, ours) in versions.iter().enumerate() {
                for (b, theirs) in versions.iter().enumerate() {
                    if rng.below(every) != 0 {
                        continue;
                    }
                    let best = history.best(&history.0[a].holds, &history.0[b].holds);
                    let mut best: Vec<VersionId> =
                        best.iter().map(|&v| versions[v].version_id()).collect();
                    best.sort_by(|x, y| y.cmp(x));
                    assert_eq!(merge_bases(ours, theirs).as_ref(), Ok(&best));
                    if let [base] = best[..] {
                        let base = versions.iter().find(|v| v.version_id() == base).unwrap();
                        assert_eq!(merge_changes(ours, theirs), diff(base, theirs));
                    }
                    let [crossed, conflict, baseless] = history.check(a, b, ours, theirs);
                    counts[0] += 1;
                    counts[1] += usize::from(crossed);
                    counts[2] += usize::from(conflict);
                    counts[3] += usize::from(baseless);
                }
            }
        };
        let versions: Vec<Snapshot> = history.0.iter().map(|m| m.version.clone()).collect();
        check(&history, &versions, 2);

        // The same after a reload, and from a copy over HTTP.
        let dir = TempDir::new();
        let repo = Repository::init(dir.0.join("origin")).unwrap();
        let (history, ids) = stored(&history, &repo);
        for (n, id) in ids.iter().enumerate() {
            repo.update_ref(&format!("v{n}"), Some(*id), None).unwrap();
        }
        let load = |repo: &Repository| -> Vec<Snapshot> {
            let repo = Repository::open(repo.path()).unwrap();
            ids.iter()
                .rev()
                .map(|&id| repo.load(id).unwrap())
                .rev()
                .collect()
        };
        let loaded = load(&repo);
        check(&history, &loaded, 4);
        // A merge that this library made is known as one again.
        let known = |v: &&Snapshot| v.meta().merged.is_none() || v.meta().explained;
        if !foreign {
            unexplained += loaded.len() - loaded.iter().filter(known).count();
        }
        if seed % 8 == 0 {
            let server = RepositoryServer::start(repo, "127.0.0.1:0", None).unwrap();
            let remote = RemoteRepository::new(&server.url()).unwrap();
            let copy = Repository::clone_from(&remote, dir.0.join("copy")).unwrap();
            server.stop();
            check(&history, &load(&copy), 4);
        }
    }
    let [merges, crossed, conflicts, baseless] = counts;
    eprintln!(
        "{merges} merges, {crossed} crossed, {conflicts} conflicts, {baseless} without a base"
    );
    eprintln!("{unexplained} merges of this library not explained after a reload");
    assert!(
        crossed > 1000 && conflicts > 1000 && baseless > 10,
        "{counts:?}"
    );
    assert!(unexplained * 100 < merges, "{counts:?}");
}
