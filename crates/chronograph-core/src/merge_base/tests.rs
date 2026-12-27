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
    /// For a merge: whether it is the one of its two versions, and every difference between them comes
    /// from a commit of either.
    explained: bool,
}

#[derive(Default)]
struct History(Vec<Made>);

/// What a merge makes of an element that its two sides differ in.
enum Decision {
    Keep,
    Take,
    /// With the base, if the element has one.
    Conflict(Option<Option<Value>>),
}

/// What a merge should do.
struct Outcome {
    /// What it changes in ours, and its conflicts: the base (if there is one) and the value of theirs.
    changed: BTreeMap<Element, (Option<Option<Value>>, Option<Value>)>,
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
            explained: false,
        });
        let v = self.0.len() - 1;
        self.0[v].explained = merged.is_some() && self.is_plain(v) && self.has_authors(v);
    }

    /// Whether merge `v` has the content that a merge of its two versions gives.
    fn is_plain(&self, v: usize) -> bool {
        let (parent, merged) = (self.0[v].parent.unwrap(), self.0[v].merged.unwrap());
        let made = self.merge(&self.0[parent].content, &self.0[parent].holds, merged);
        made.conflicts.is_empty() && made.content == self.0[v].content
    }

    /// Whether every difference between the two versions of merge `v` comes from a commit that one
    /// of them alone contains.
    fn has_authors(&self, v: usize) -> bool {
        let [p, q] = [self.0[v].parent, self.0[v].merged].map(|link| &self.0[link.unwrap()]);
        let mut elements = p.content.keys().chain(q.content.keys());
        elements.all(|x| {
            p.content.get(x) == q.content.get(x)
                || self.has_changed(&p.holds, &q.holds, x)
                || self.has_changed(&q.holds, &p.holds, x)
        })
    }

    /// Whether a commit has changed `x` that is among `holds` and not among `others`. A merge has no
    /// changes of its own, unless it is not explained: then it can have changed everything.
    fn has_changed(&self, holds: &BTreeSet<usize>, others: &BTreeSet<usize>, x: &Element) -> bool {
        holds.difference(others).any(|&v| {
            let made = &self.0[v];
            let before = made.parent.and_then(|p| self.0[p].content.get(x));
            match made.merged {
                Some(_) => !made.explained,
                None => made.content.get(x) != before,
            }
        })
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

    fn value(&self, v: usize, x: &Element) -> Option<Value> {
        self.0[v].content.get(x).cloned()
    }

    /// What a merge of `versions` makes of `x`, `None` if that is a conflict.
    fn base(&self, versions: &[usize], x: &Element) -> Option<Option<Value>> {
        let outdated = |u: usize| {
            versions.iter().any(|&v| {
                let (now, after) = (self.value(u, x), self.value(v, x));
                let take = || self.decide(&now, &self.0[u].holds, v, x);
                now != after && matches!(take(), Decision::Take)
            })
        };
        let mut current: Vec<_> = versions
            .iter()
            .filter(|&&v| !outdated(v))
            .map(|&v| self.value(v, x))
            .collect();
        current.dedup();
        if current.len() == 1 {
            current.pop()
        } else {
            None
        }
    }

    /// Decides on an element that is `now` in a version that contains `holds`, and differs in `b`.
    fn decide(
        &self,
        now: &Option<Value>,
        holds: &BTreeSet<usize>,
        b: usize,
        x: &Element,
    ) -> Decision {
        let best = self.best(holds, &self.0[b].holds);
        let base = if let [base] = best[..] {
            Some(self.value(base, x))
        } else {
            let by_ours = self.has_changed(holds, &self.0[b].holds, x);
            let by_theirs = self.has_changed(&self.0[b].holds, holds, x);
            match (by_ours, by_theirs) {
                (true, false) => return Decision::Keep,
                (false, true) => return Decision::Take,
                _ => self.base(&best, x),
            }
        };
        match base {
            Some(base) if base == *now => Decision::Take,
            Some(base) if base == self.value(b, x) => Decision::Keep,
            base => Decision::Conflict(base),
        }
    }

    /// Merges version `b` into a version with `ours` that contains `holds`.
    fn merge(&self, ours: &Content, holds: &BTreeSet<usize>, b: usize) -> Outcome {
        let mut out = Outcome {
            changed: BTreeMap::new(),
            conflicts: BTreeSet::new(),
            content: ours.clone(),
        };
        let elements: BTreeSet<&Element> = ours.keys().chain(self.0[b].content.keys()).collect();
        for x in elements {
            let (now, after) = (ours.get(x).cloned(), self.value(b, x));
            if now == after {
                continue;
            }
            let base = match self.decide(&now, holds, b, x) {
                Decision::Keep => continue,
                Decision::Take => {
                    match after.clone() {
                        Some(value) => out.content.insert(x.clone(), value),
                        None => out.content.remove(x),
                    };
                    Some(now)
                }
                Decision::Conflict(base) => {
                    out.conflicts.insert(x.clone());
                    base
                }
            };
            out.changed.insert(x.clone(), (base, after));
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
                if history.0.last().unwrap().explained {
                    history.0.pop(); // the same as a merge of this library
                }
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
                Some(merged) if self.is_plain(v) => {
                    let mut both = holds.clone();
                    both.extend(&self.0[parent].holds);
                    self.merge(&ours, &both, merged)
                }
                // The changes of a commit are those since its parent.
                _ => self.merge(&ours, &self.0[parent].holds, v),
            };
            if let Some(merged) = self.0[v].merged {
                holds.extend(&self.0[merged].holds);
            }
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
        let listed = changes(&d, multi);
        assert!(listed.keys().eq(outcome.changed.keys()), "{context}: {d:?}");
        let mut baseless = false;
        for (x, (before, after)) in &listed {
            let (base, expected) = &outcome.changed[x];
            assert_eq!(after, expected, "{context}: {x:?}");
            if let Some(base) = base {
                assert_eq!(before, base, "{context}: {x:?}");
            } else {
                // A value that is on neither side, so that it is a conflict.
                baseless = true;
                assert!(before.as_ref() != self.0[a].content.get(x) && before != after);
            }
        }

        let mut w = ours.branch();
        let applied = w.apply_diff(&d).map(|()| content(&w.commit("applied")));
        let merged = merge(ours, theirs, "merge");
        assert_eq!(merged.as_ref().map(content).map_err(Clone::clone), applied);
        let conflicts = match &merged {
            Ok(merged) => {
                assert_eq!(content(merged), outcome.content, "{context}");
                assert!(is_valid(&outcome.content, multi) && outcome.conflicts.is_empty());
                assert_eq!(diff(ours, merged).as_ref(), Ok(&d), "{context}");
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
            assert_eq!(base, listed[&x].0, "{context}: {c}");
            assert!(found.insert(x));
        }
        assert_eq!(found, outcome.conflicts, "{context}");
        assert!(
            !found.is_empty() || !is_valid(&outcome.content, multi),
            "{context}"
        );
        [best.len() > 1, true, baseless]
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
        let explained = |versions: &[Snapshot]| -> Vec<bool> {
            let known = versions.iter().map(|v| {
                let links = [&v.meta().parent, &v.meta().merged];
                assert!(
                    links
                        .iter()
                        .all(|link| link.as_ref().is_none_or(|l| v.meta().is_later_than(l)))
                );
                v.meta().explained
            });
            known.collect()
        };
        let expected = |history: &History| -> Vec<bool> {
            history.0.iter().map(|made| made.explained).collect()
        };
        assert_eq!(explained(&versions), expected(&history), "seed {seed}");

        // The same after a reload in any order, and from a copy over HTTP.
        let dir = TempDir::new();
        let repo = Repository::init(dir.0.join("origin")).unwrap();
        let (history, ids) = stored(&history, &repo);
        for (n, id) in ids.iter().enumerate() {
            repo.update_ref(&format!("v{n}"), Some(*id), None).unwrap();
        }
        let load = |repo: &Repository| -> Vec<Snapshot> {
            let repo = Repository::open(repo.path()).unwrap();
            let mut rng = Rng(seed);
            for _ in 0..rng.below(1 + ids.len() as u64) {
                repo.load(ids[rng.below(ids.len() as u64) as usize])
                    .unwrap();
            }
            ids.iter().map(|&id| repo.load(id).unwrap()).collect()
        };
        let loaded = load(&repo);
        check(&history, &loaded, 4);
        assert_eq!(explained(&loaded), expected(&history), "seed {seed}");
        if !foreign {
            let known = history
                .0
                .iter()
                .filter(|v| v.merged.is_some() && !v.explained);
            unexplained += known.count();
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
    eprintln!("{unexplained} merges of this library are not explained");
    assert!(
        crossed > 1000 && conflicts > 1000 && baseless > 10,
        "{counts:?}"
    );
    assert!(unexplained * 100 < merges, "{counts:?}");
}

/// What two branches do in every round, besides a commit of each.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Habit {
    /// `main` merges `dev`.
    OneWay,
    /// So does `dev` afterwards with `main`.
    InTurn,
    /// Both at the same time: neither merge contains the other one.
    Crossed,
}

/// Two branches after `n` rounds, with a commit each since then. At the end of every round both merge
/// `shared` other branches, which have a commit each, too.
fn rounds(habit: Habit, shared: usize, n: i64) -> [Snapshot; 2] {
    let commit = |on: &Snapshot, node: &str, i: i64| {
        let mut w = on.branch();
        w.set_node_attr(node, "k", i).unwrap();
        w.commit("commit")
    };
    let mut g = Graph::directed();
    g.add_nodes(["main", "dev", "x", "y"]).unwrap();
    let root = g.commit("root");
    let (mut main, mut dev) = (root.clone(), root.clone());
    let mut others: Vec<_> = ["x", "y"].map(|node| (node, root.clone())).into();
    others.truncate(shared);
    for i in 1..=n {
        main = commit(&main, "main", i);
        dev = commit(&dev, "dev", i);
        let merged = merge(&main, &dev, "dev into main").unwrap();
        match habit {
            Habit::OneWay => {}
            Habit::InTurn => dev = merge(&dev, &merged, "main into dev").unwrap(),
            Habit::Crossed => dev = merge(&dev, &main, "main into dev").unwrap(),
        }
        main = merged;
        for (node, other) in &mut others {
            *other = commit(other, node, i);
            [main, dev] = [main, dev].map(|v| merge(&v, other, "another branch").unwrap());
        }
    }
    [commit(&main, "main", -1), commit(&dev, "dev", -1)]
}

/// The versions visited and links followed since the last call.
fn taken() -> usize {
    let counters = [
        &VERSIONS_SEARCHED,
        &work::LINKS_FOLLOWED,
        &work::PATH_ENTRIES,
    ];
    counters.into_iter().map(work::take).sum()
}

#[test]
fn a_merge_takes_the_same_work_after_any_number_of_merges() {
    let work = |[main, dev]: [Snapshot; 2]| {
        taken();
        let merged = merge(&main, &dev, "merge").unwrap();
        let work = taken();
        let values = ["main", "dev"].map(|node| merged.node_attr(node, "k").unwrap());
        assert_eq!(values, [Some(Value::Int(-1)), Some(Value::Int(-1))]);
        work
    };
    let habits = [Habit::OneWay, Habit::InTurn, Habit::Crossed];
    for (habit, shared) in habits.into_iter().flat_map(|h| [0, 1, 2].map(|n| (h, n))) {
        let case = format!("{habit:?}, {shared} other branches");
        let [few, many] = [40, 400].map(|n| work(rounds(habit, shared, n)));
        assert!(few == many && few < 200, "{case}: {few}, {many}");
        // The same from a repository, whichever branch is loaded first. The merges are made again
        // there, which takes the same work for each.
        let loads = [15, 30].map(|n| {
            let dir = TempDir::new();
            let repo = Repository::init(dir.0.join("repo")).unwrap();
            let ids = rounds(habit, shared, n).map(|v| repo.store(&v).unwrap());
            [0, 1].map(|first| {
                let repo = Repository::open(repo.path()).unwrap();
                taken();
                repo.load(ids[first]).unwrap();
                let loaded = ids.map(|id| repo.load(id).unwrap());
                let load = taken();
                let after = work(loaded);
                assert!(after < few + 5, "{case}: {few}, {after}");
                load
            })
        });
        let [short, long] = loads;
        let linear = short.iter().zip(&long).all(|(a, b)| 2 * b < 5 * a);
        assert!(linear, "{case}: {short:?}, {long:?}");
    }
}

/// In every round, `main` changes an element, `dev` changes it and changes it back, and both merge each
/// other. That `dev` has the old value can only be seen through all rounds before.
#[test]
fn a_search_for_a_base_that_takes_too_long_is_an_error() {
    let commit = |on: &Snapshot, value: i64| {
        let mut w = on.branch();
        w.set_node_attr("a", "k", value).unwrap();
        w.commit("commit")
    };
    let small = std::thread::Builder::new().stack_size(512 << 10);
    let search = small.spawn(move || {
        let mut g = Graph::directed();
        g.add_node("a").unwrap();
        g.set_node_attr("a", "k", 0).unwrap();
        let root = g.commit("root");
        let (mut main, mut dev) = (root.clone(), root);
        for round in 1.. {
            main = commit(&main, round);
            dev = commit(&commit(&dev, -1), round - 1);
            let merged = [merge(&main, &dev, ""), merge(&dev, &main, "")];
            let [Ok(ours), Ok(theirs)] = merged else {
                return (round, [main, dev], merged.map(|m| m.unwrap_err()));
            };
            assert_eq!(content(&ours), content(&theirs));
            assert_eq!(ours.node_attr("a", "k").unwrap(), Some(Value::Int(round)));
            (main, dev) = (ours, theirs);
        }
        unreachable!("the search has a limit")
    });
    let (round, [main, dev], errors) = search.unwrap().join().unwrap();
    let limit = super::MAX_PAIRS as i64;
    assert!((limit..limit + 5).contains(&round), "{round}");
    for error in errors {
        let expected = "attribute \"k\" of node \"a\" has changed on both sides";
        assert!(
            matches!(&error, Error::LimitExceeded(m) if m.starts_with(expected)),
            "{error}"
        );
    }
    // As the message says, one value on both sides is a way out, for later merges too.
    let dev = commit(&dev, round);
    let settled = merge(&main, &dev, "merge").unwrap();
    assert_eq!(settled.node_attr("a", "k"), Ok(Some(Value::Int(round))));
    let next = merge(&settled, &commit(&dev, -5), "merge").unwrap();
    assert_eq!(next.node_attr("a", "k"), Ok(Some(Value::Int(-5))));
}

/// A repository can hold a merge that something else has made. Its content stays, whatever a merge of
/// the two versions would give.
#[test]
fn a_merge_made_in_another_way_keeps_its_content() {
    let set = |on: &Snapshot, node: &str| {
        let mut w = on.branch();
        w.set_node_attr(node, "k", 1).unwrap();
        w.commit(node)
    };
    let has = |s: &Snapshot| ["a", "b", "c"].map(|node| !s.node_attrs(node).unwrap().is_empty());
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let root = g.commit("root");
    let theirs = set(&root, "a");
    let mut w = set(&root, "b").branch();
    w.merging = Some(Merging {
        version: theirs.inner.meta.clone(),
        explained: false,
    });
    let merged = w.commit("nothing of theirs");
    assert_eq!(has(&merged), [false, true, false]);

    let moved = rebase(&merged, &set(&root, "c")).unwrap();
    assert_eq!(
        (has(&moved), moved.meta().explained),
        ([false, true, true], false)
    );
    // Where the new base has undone the change itself, a merge would give this, too.
    let undone = merge(&set(&root, "c"), &theirs, "merge").unwrap();
    let undone = revert(&undone, theirs.version_id(), "undo").unwrap();
    let moved = rebase(&merged, &undone).unwrap();
    assert_eq!(
        (has(&moved), moved.meta().explained),
        ([false, true, true], true)
    );

    // Its change of `a` is no commit's, but it counts as one.
    let later = merge(&merged, &set(&theirs, "c"), "merge theirs again").unwrap();
    assert_eq!(has(&later), [false, true, true]);
    let crossed = merge(&set(&theirs, "c"), &merged, "merge that merge").unwrap();
    assert_eq!(has(&crossed), [false, true, true]);
}
