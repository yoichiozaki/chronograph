//! Conflicts that a rule settles (`MergeOptions`): random versions of every kind of graph against a model of the
//! definition, each function by example, and what later merges make of such a merge.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chronograph_core::rdf::{self, Format, ParseOptions, Prefixes};
use chronograph_core::sparql::{self, UpdateOptions};
use chronograph_core::{
    Attrs, Conflict, Error, Graph, MergeOptions, Nodes, Repository, Resolution, Result, Snapshot,
    Value, VersionId, amend_with, diff, merge, merge_bases, merge_changes_with, merge_with,
    rebase_with, revert_with, topological_sort,
};
use common::{ONE_IN, Rng};

fn ours<'r>() -> MergeOptions<'r> {
    MergeOptions::new().with_resolution(Resolution::Ours)
}

fn theirs<'r>() -> MergeOptions<'r> {
    MergeOptions::new().with_resolution(Resolution::Theirs)
}

fn conflicts(e: Error) -> Vec<Conflict> {
    match e {
        Error::MergeConflict(found)
        | Error::ReplayConflict {
            conflicts: found, ..
        } => found,
        other => panic!("{other:?}"),
    }
}

/// The seeds of a random test. In a campaign, that is `CHRONOGRAPH_PROPTEST_CASES` of them, beginning with
/// `CHRONOGRAPH_PROPTEST_SEED`.
fn seeds(default: usize) -> std::ops::Range<u64> {
    let given = |name| std::env::var(name).ok()?.parse().ok();
    let first = given("CHRONOGRAPH_PROPTEST_SEED").unwrap_or(0);
    let count = given("CHRONOGRAPH_PROPTEST_CASES").unwrap_or((default / ONE_IN) as u64);
    first..first + count
}

/// A repository in a directory of its own, which goes with it.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> (Scratch, Repository) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("chronograph-rules-{}-{n}", std::process::id());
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

// ------------------------------------------------------------------ the definition, on plain maps

type Bag = BTreeMap<String, Value>;

/// Two ends, and a key in a multigraph.
type LinkId = (String, String, String);

/// The content of a graph. The state of a link is its weight and its attributes.
#[derive(Clone, Debug, Default, PartialEq)]
struct World {
    nodes: BTreeMap<String, Bag>,
    links: BTreeMap<LinkId, (u64, Bag)>,
}

#[derive(Clone, Copy, Debug)]
struct Kind {
    directed: bool,
    multi: bool,
    nodes: Nodes,
}

/// The three-way rule for one value, where `winner` wins a conflict.
fn three_way<T: Clone + PartialEq>(base: &T, winner: &T, loser: &T) -> T {
    if winner == base { loser } else { winner }.clone()
}

fn bags(base: &Bag, winner: &Bag, loser: &Bag) -> Bag {
    let keys: BTreeSet<&String> = base
        .keys()
        .chain(winner.keys())
        .chain(loser.keys())
        .collect();
    let value = |k: &&String| {
        let [b, w, l] = [base, winner, loser].map(|bag| bag.get(*k).cloned());
        Some(((*k).clone(), three_way(&b, &w, &l)?))
    };
    keys.iter().filter_map(value).collect()
}

/// Whether some attribute has another value than before, or a new one.
fn sets(before: &Bag, after: &Bag) -> bool {
    after.iter().any(|(k, v)| before.get(k) != Some(v))
}

impl World {
    fn links_at<'w>(&'w self, id: &'w str) -> impl Iterator<Item = (&'w LinkId, &'w (u64, Bag))> {
        let at = move |(u, v, _): &LinkId| u == id || v == id;
        self.links.iter().filter(move |(link, _)| at(link))
    }

    /// Whether this version has made something of a link that `base` has.
    fn has_changed(&self, base: &World, link: &LinkId, multi: bool) -> bool {
        let (before, now) = (&base.links[link], &self.links[link]);
        if multi {
            // A parallel edge is one value.
            before != now
        } else {
            before.0 != now.0 || sets(&before.1, &now.1)
        }
    }

    /// Whether this version has made something of a node that `base` has: other attributes, or a link
    /// that is new or not as it was.
    fn uses(&self, base: &World, id: &str, multi: bool) -> bool {
        sets(&base.nodes[id], &self.nodes[id])
            || self.links_at(id).any(|(link, _)| {
                !base.links.contains_key(link) || self.has_changed(base, link, multi)
            })
    }

    /// The nodes that follow from links and attributes.
    fn with_implied_nodes(mut self) -> World {
        let ends = self.links.keys().flat_map(|(u, v, _)| [u, v]);
        let ends: BTreeSet<String> = ends.cloned().collect();
        self.nodes
            .retain(|id, bag| ends.contains(id) || !bag.is_empty());
        for id in ends {
            self.nodes.entry(id).or_default();
        }
        self
    }
}

/// What a merge of the two versions is where `winner` wins every conflict.
fn combined(base: &World, winner: &World, loser: &World, kind: Kind) -> World {
    let implied = kind.nodes == Nodes::Implied;
    let mut out = World::default();
    let none = Bag::new();
    let all = |of: fn(&World) -> Vec<&String>| -> BTreeSet<String> {
        let ids = [base, winner, loser].into_iter().flat_map(of);
        ids.cloned().collect()
    };
    for id in all(|w| w.nodes.keys().collect()) {
        let [b, w, l] = [base, winner, loser].map(|world| world.nodes.get(&id));
        let bag = if implied {
            // Every attribute is an element of its own, and nodes follow.
            Some(bags(
                b.unwrap_or(&none),
                w.unwrap_or(&none),
                l.unwrap_or(&none),
            ))
        } else {
            match (b, w, l) {
                (_, Some(w), Some(l)) => Some(bags(b.unwrap_or(&none), w, l)),
                // The loser has removed it, unless the winner needs it.
                (Some(_), Some(w), None) => winner.uses(base, &id, kind.multi).then(|| w.clone()),
                // The winner has removed it, whatever the loser has made of it.
                (Some(_), None, _) => None,
                (None, w, l) => w.or(l).cloned(),
            }
        };
        out.nodes.extend(bag.map(|bag| (id, bag)));
    }
    let links = [base, winner, loser]
        .into_iter()
        .flat_map(|w| w.links.keys());
    let links: BTreeSet<&LinkId> = links.collect();
    for link in links {
        let [b, w, l] = [base, winner, loser].map(|world| world.links.get(link));
        let state = match (b, w, l) {
            (_, Some(w), Some(l)) if kind.multi => Some(match b {
                Some(b) => three_way(b, w, l),
                None => w.clone(),
            }),
            (_, Some(w), Some(l)) => {
                let before = b.map_or(&none, |b| &b.1);
                let weight = three_way(&b.map(|b| b.0), &Some(w.0), &Some(l.0));
                Some((weight.unwrap(), bags(before, &w.1, &l.1)))
            }
            (Some(_), Some(w), None) => {
                // Gone for its own sake or with a node: if that stays, so does what it had.
                let ends = [&link.0, &link.1];
                let with_node = !implied && ends.iter().any(|end| !loser.nodes.contains_key(*end));
                let stays = winner.has_changed(base, link, kind.multi) || with_node;
                stays.then(|| w.clone())
            }
            (Some(_), None, _) => None,
            (None, w, l) => w.or(l).cloned(),
        };
        let has_ends = implied
            || [&link.0, &link.1]
                .iter()
                .all(|x| out.nodes.contains_key(*x));
        if let Some(state) = state.filter(|_| has_ends) {
            out.links.insert(link.clone(), state);
        }
    }
    if implied {
        out.with_implied_nodes()
    } else {
        out
    }
}

fn bag_of(attrs: &Attrs) -> Bag {
    attrs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn attrs_of(bag: &Bag) -> Attrs {
    bag.iter()
        .map(|(k, v)| (k.as_str().into(), v.clone()))
        .collect()
}

fn content(s: &Snapshot) -> World {
    let nodes = s.nodes_with_attrs().into_iter();
    let nodes = nodes.map(|(id, attrs)| (id.to_string(), bag_of(&attrs)));
    let links: Vec<(LinkId, (u64, Bag))> = if s.is_multigraph() {
        let edges = s.parallel_edges().unwrap().into_iter();
        let edges = edges.map(|e| {
            let id = (e.u.to_string(), e.v.to_string(), e.key.to_string());
            (id, (e.weight, bag_of(&e.attrs)))
        });
        edges.collect()
    } else {
        let edges = s.edges_with_attrs().into_iter();
        let edges = edges.map(|(u, v, w, attrs)| {
            let id = (u.to_string(), v.to_string(), String::new());
            (id, (w, bag_of(&attrs)))
        });
        edges.collect()
    };
    World {
        nodes: nodes.collect(),
        links: links.into_iter().collect(),
    }
}

/// A commit on `on` that gives it the content of `world`.
fn commit(on: &Snapshot, world: &World) -> Snapshot {
    let mut g = on.branch();
    let now = content(on);
    let multi = on.is_multigraph();
    for (link @ (u, v, key), (weight, bag)) in &now.links {
        if world.links.get(link) != Some(&(*weight, bag.clone())) {
            if multi {
                g.remove_parallel_edge(u, v, key).unwrap();
            } else if !world.links.contains_key(link) {
                g.remove_edge(u, v).unwrap();
            }
        }
    }
    for id in now.nodes.keys().filter(|id| !world.nodes.contains_key(*id)) {
        g.remove_node(id).unwrap();
    }
    for (id, bag) in &world.nodes {
        if !now.nodes.contains_key(id) {
            g.add_node(id).unwrap();
        }
        let none = Bag::new();
        let before = now.nodes.get(id).unwrap_or(&none);
        for k in before.keys().filter(|k| !bag.contains_key(*k)) {
            g.remove_node_attr(id, k).unwrap();
        }
        for (k, v) in bag.iter().filter(|(k, v)| before.get(*k) != Some(v)) {
            g.set_node_attr(id, k, v.clone()).unwrap();
        }
    }
    for (link @ (u, v, key), (weight, bag)) in &world.links {
        let before = now.links.get(link);
        if before == Some(&(*weight, bag.clone())) {
            continue;
        }
        if multi {
            g.add_parallel_edge(u, v, Some(key), *weight, attrs_of(bag))
                .unwrap();
            continue;
        }
        match before {
            None => g.add_edge(u, v, *weight).unwrap(),
            Some((w, _)) if w != weight => g.set_weight(u, v, *weight).unwrap(),
            Some(_) => {}
        }
        let none = Bag::new();
        let before = before.map_or(&none, |b| &b.1);
        for k in before.keys().filter(|k| !bag.contains_key(*k)) {
            g.remove_edge_attr(u, v, k).unwrap();
        }
        for (k, x) in bag.iter().filter(|(k, x)| before.get(*k) != Some(x)) {
            g.set_edge_attr(u, v, k, x.clone()).unwrap();
        }
    }
    let made = g.commit("");
    assert_eq!(content(&made), *world);
    made
}

fn empty(kind: Kind) -> Snapshot {
    let g = if kind.multi {
        Graph::new_multi(kind.directed)
    } else {
        Graph::new(kind.directed)
    };
    let mut g = g;
    g.commit("empty")
}

/// A version to begin with, where almost everything is linked and has attributes.
fn grown(rng: &mut Rng, kind: Kind) -> World {
    let mut out = World::default();
    while out.links.len() < 6 {
        out = edited(rng, &out, kind, 12);
    }
    out
}

/// Changes some things of a version.
fn edited(rng: &mut Rng, world: &World, kind: Kind, edits: u64) -> World {
    let mut out = world.clone();
    let ids = ["a", "b", "c", "d"];
    let bag = |rng: &mut Rng, bag: &mut Bag| {
        let key = rng.pick(&["k", "l"]).to_string();
        match rng.below(3) {
            0 => drop(bag.remove(&key)),
            _ => drop(bag.insert(key, Value::Int(rng.below(3) as i64))),
        }
    };
    for _ in 0..edits {
        let id = rng.pick(&ids).to_string();
        let (mut u, mut v) = (id.clone(), rng.pick(&ids).to_string());
        if !kind.directed && u > v {
            std::mem::swap(&mut u, &mut v);
        }
        let key = if kind.multi {
            *rng.pick(&["x", "y"])
        } else {
            ""
        };
        let link = (u.clone(), v.clone(), key.to_string());
        match rng.below(8) {
            0 => {
                out.nodes.remove(&id);
                out.links.retain(|(u, v, _), _| *u != id && *v != id);
            }
            1 => drop(out.nodes.entry(id).or_default()),
            2 => drop(out.links.remove(&link)),
            3 | 4 => {
                if let Some(attrs) = out.nodes.get_mut(&id) {
                    bag(rng, attrs);
                }
            }
            5 => {
                if let Some((_, attrs)) = out.links.get_mut(&link) {
                    bag(rng, attrs);
                }
            }
            _ => {
                let implied = kind.nodes == Nodes::Implied;
                if implied || (out.nodes.contains_key(&u) && out.nodes.contains_key(&v)) {
                    let weight = 1 + rng.below(3);
                    out.links.entry(link).or_insert((weight, Bag::new())).0 = weight;
                }
            }
        }
    }
    match kind.nodes {
        Nodes::Implied => out.with_implied_nodes(),
        _ => out,
    }
}

fn kinds() -> impl Iterator<Item = Kind> {
    let flags = [false, true];
    flags.into_iter().flat_map(move |directed| {
        flags.into_iter().flat_map(move |multi| {
            [Nodes::Explicit, Nodes::Implied].map(|nodes| Kind {
                directed,
                multi,
                nodes,
            })
        })
    })
}

/// Every conflict of random versions, with either side as the winner, against the definition: the
/// merge, the one the other way round for the other side, the change set that says it beforehand, and a
/// rebase, a revert and a publish that come to the same.
#[test]
fn the_side_that_wins_has_what_it_has_made() {
    let (mut settled, mut plain) = (0, 0);
    for kind in kinds() {
        for seed in seeds(3_000) {
            let mut rng = Rng::new(seed);
            let base = grown(&mut rng, kind);
            let sides = [(); 2].map(|()| {
                let edits = 2 + rng.below(8);
                edited(&mut rng, &base, kind, edits)
            });
            let at_base = commit(&empty(kind), &base);
            let [a, b] = [0, 1].map(|i| commit(&at_base, &sides[i]));
            let context = format!("{kind:?}, seed {seed}\n{base:?}\n{sides:?}");
            let has_conflicts = merge_with(&a, &b, "", None, kind.nodes).is_err();
            *(if has_conflicts {
                &mut settled
            } else {
                &mut plain
            }) += 1;

            let expected = [
                combined(&base, &sides[0], &sides[1], kind),
                combined(&base, &sides[1], &sides[0], kind),
            ];
            let (ours, theirs) = (
                || ours().with_nodes(kind.nodes),
                || theirs().with_nodes(kind.nodes),
            );
            let results = [
                ("a, ours", merge_with(&a, &b, "", None, ours()), 0),
                ("a, theirs", merge_with(&a, &b, "", None, theirs()), 1),
                ("b, ours", merge_with(&b, &a, "", None, ours()), 1),
                ("b, theirs", merge_with(&b, &a, "", None, theirs()), 0),
                ("rebase, ours", rebase_with(&b, &a, ours()), 0),
                ("rebase, theirs", rebase_with(&b, &a, theirs()), 1),
            ];
            for (name, result, winner) in results {
                let made = result.unwrap_or_else(|e| panic!("{name}: {e}\n{context}"));
                assert_eq!(content(&made), expected[winner], "{name}\n{context}");
            }
            for (options, winner) in [(ours(), 0), (theirs(), 1)] {
                let changes = merge_changes_with(&a, &b, options).unwrap();
                let mut w = a.branch();
                w.apply_diff_with(&changes, kind.nodes)
                    .unwrap_or_else(|e| panic!("{e}\n{changes:?}\n{context}"));
                let made = w.commit("");
                assert_eq!(content(&made), expected[winner], "{changes:?}\n{context}");
                assert_eq!(diff(&a, &made).unwrap(), changes, "{context}");
            }
            // Undoing a commit is a merge of what was before it.
            let undone = commit(&commit(&empty(kind), &sides[1]), &base);
            let later = commit(&undone, &sides[0]);
            let made = revert_with(&later, undone.version_id(), "", theirs()).unwrap();
            assert_eq!(content(&made), expected[1], "revert\n{context}");
        }
    }
    assert!(settled > plain / 2, "{settled} of {plain} with conflicts");
}

/// A merge that a rule has settled contains what it merged: what comes later starts from there, on either
/// side, also after a repository has loaded it.
#[test]
fn later_merges_start_from_a_merge_that_a_rule_has_settled() {
    let mut again = 0;
    for kind in kinds() {
        for seed in seeds(400) {
            let mut rng = Rng::new(seed);
            let base = grown(&mut rng, kind);
            let sides = [(); 2].map(|()| {
                let edits = 2 + rng.below(8);
                edited(&mut rng, &base, kind, edits)
            });
            let at_base = commit(&empty(kind), &base);
            let [a, b] = [0, 1].map(|i| commit(&at_base, &sides[i]));
            let rule = || {
                let rule = if seed % 2 == 0 { ours() } else { theirs() };
                rule.with_nodes(kind.nodes)
            };
            let made = merge_with(&a, &b, "settled", None, rule()).unwrap();
            let context = format!("{kind:?}, seed {seed}\n{base:?}\n{sides:?}");

            let mut pairs = vec![(made.clone(), b.clone())];
            if seed % 5 == 0 {
                // (Every file is written to the disk, so not each time.)
                let (_dir, repo) = Scratch::new();
                let stored = repo.store(&made).unwrap();
                assert_eq!(stored, made.commit_id());
                let other = Repository::open(repo.path()).unwrap();
                let loaded = other.load(stored).unwrap();
                assert_eq!(content(&loaded), content(&made), "{context}");
                pairs.push((loaded, other.load(repo.store(&b).unwrap()).unwrap()));
            }
            for (made, b) in &pairs {
                assert_eq!(merge_bases(made, b).unwrap(), [b.version_id()]);
                // Nothing new comes from what was merged, and the other side gets the decisions.
                let same = merge_with(made, b, "", None, kind.nodes).unwrap();
                assert_eq!(content(&same), content(made), "{context}");
                let back = merge_with(b, made, "", None, kind.nodes).unwrap();
                assert_eq!(content(&back), content(made), "{context}");

                // The other side goes on: only that is merged, by the three-way rule from there.
                let next = edited(&mut rng.clone(), &content(b), kind, 2);
                let next = commit(b, &next);
                let result = merge_with(made, &next, "", None, rule()).unwrap();
                let (winner, loser) = match seed % 2 {
                    0 => (content(made), content(&next)),
                    _ => (content(&next), content(made)),
                };
                let expected = combined(&content(b), &winner, &loser, kind);
                assert_eq!(
                    content(&result),
                    expected,
                    "{context}\n{:?}",
                    content(&next)
                );
                again += 1;
            }
        }
    }
    assert!(again > 0);
}

/// Two branches that have merged each other, each with its own rule, have several versions in common. It
/// makes no difference which of them merges the other one.
#[test]
fn crossed_merges_give_the_same_in_both_directions() {
    let mut disputed = 0;
    for kind in kinds() {
        for seed in seeds(1_500) {
            let mut rng = Rng::new(seed);
            let base = grown(&mut rng, kind);
            let at_base = commit(&empty(kind), &base);
            let [a, b] = [(); 2].map(|()| {
                let edits = 2 + rng.below(8);
                commit(&at_base, &edited(&mut rng, &base, kind, edits))
            });
            let one_of = |first| if first { ours() } else { theirs() };
            let mut crossed = [(&a, &b), (&b, &a)].map(|(a, b)| {
                let rule = one_of(rng.below(2) == 0).with_nodes(kind.nodes);
                merge_with(a, b, "", None, rule).unwrap()
            });
            for side in &mut crossed {
                let edits = rng.below(3);
                *side = commit(side, &edited(&mut rng, &content(side), kind, edits));
            }
            let [x, y] = &crossed;
            disputed += usize::from(merge_with(x, y, "", None, kind.nodes).is_err());
            for first in [true, false] {
                let there = one_of(first).with_nodes(kind.nodes);
                let back = one_of(!first).with_nodes(kind.nodes);
                assert_eq!(
                    content(&merge_with(x, y, "", None, there).unwrap()),
                    content(&merge_with(y, x, "", None, back).unwrap()),
                    "{kind:?}, seed {seed}, {first}"
                );
            }
        }
    }
    assert!(disputed > 100, "{disputed}");
}

/// Of two merges in which either side has won, one has the edge or the node, and the other one has not. Where a
/// conflict about an attribute brings it back, it is there with all that it has, in both directions.
#[test]
fn what_a_crossed_merge_brings_back_is_whole() {
    let base = version(&shop(), |g| g.set_edge_attr("depot", "shop", "lanes", 1));
    let gone = [
        version(&base, |g| g.remove_edge("depot", "shop")),
        version(&base, |g| g.remove_node("shop")),
    ];
    let more = version(&base, |g| {
        g.set_edge_attr("depot", "shop", "lanes", 2)?;
        g.set_edge_attr("depot", "shop", "name", "A 1")?;
        g.set_node_attr("shop", "price", 12)?;
        g.set_node_attr("shop", "phone", 555)
    });
    for gone in &gone {
        let with = merge_with(gone, &more, "", None, theirs()).unwrap();
        let without = merge_with(&more, gone, "", None, theirs()).unwrap();
        assert_eq!(content(&with), content(&more));
        assert!(!without.has_edge("depot", "shop"));
        let back = merge_with(&with, &without, "", None, ours()).unwrap();
        assert_eq!(content(&back), content(&more));
        let back = merge_with(&without, &with, "", None, theirs()).unwrap();
        assert_eq!(content(&back), content(&more));
    }
}

/// A random decision: a side, or a value that neither has.
fn decided(rng: &mut Rng, conflict: &Conflict) -> Resolution {
    let is_there = rng.below(3) > 0;
    match conflict {
        Conflict::Edge { .. } if rng.below(3) == 0 => Resolution::Weight(is_there.then_some(9)),
        Conflict::Attribute { ours, theirs, .. } if rng.below(3) == 0 => {
            // A parallel edge has a map with its weight.
            let record = [ours, theirs].into_iter().flatten().find_map(|v| match v {
                Value::Map(map) => Some(Attrs::clone(map)),
                _ => None,
            });
            let value = record.map_or(Value::Int(9), |mut map| {
                map.insert("weight".into(), Value::Int(9));
                Value::Map(map.into())
            });
            Resolution::Value(is_there.then_some(value))
        }
        _ if rng.below(2) == 0 => Resolution::Ours,
        _ => Resolution::Theirs,
    }
}

/// A version on the way from one to the other, on which each thing is as it was or as it will be, or has a
/// weight in between. (A thing that goes and comes again on the way is a new one for whoever removes it, too.)
fn between(rng: &mut Rng, from: &World, to: &World, kind: Kind) -> World {
    let mut out = World::default();
    for id in from.nodes.keys().chain(to.nodes.keys()) {
        let ways = [from.nodes.get(id), to.nodes.get(id)];
        let bag = ways[rng.below(2) as usize].or(ways[0]).or(ways[1]);
        out.nodes.insert(id.clone(), bag.unwrap().clone());
    }
    for link in from.links.keys().chain(to.links.keys()) {
        let ways = [from.links.get(link), to.links.get(link)];
        match ways[rng.below(2) as usize] {
            Some((_, bag)) if ways[0].is_some() && ways[0] != ways[1] && rng.below(3) == 0 => {
                out.links.insert(link.clone(), (5, bag.clone()));
            }
            Some(state) => drop(out.links.insert(link.clone(), state.clone())),
            None => drop(out.links.remove(link)),
        }
    }
    match kind.nodes {
        Nodes::Implied => out.with_implied_nodes(),
        _ => out,
    }
}

/// The version with something new that nothing else has to do with.
fn beside(world: &World, kind: Kind) -> World {
    let mut out = world.clone();
    let key = if kind.multi { "x" } else { "" };
    out.nodes.insert("z".into(), Bag::new());
    out.links
        .insert(("z".into(), "z".into(), key.into()), (1, Bag::new()));
    out
}

/// What the merge has made itself of a version that has nothing of what it merged: the values that neither
/// side had. `None` if one of them is for something that is not there.
fn with_own(world: &World, decisions: &[(Conflict, Resolution)], kind: Kind) -> Option<World> {
    let mut out = world.clone();
    let link = |u: &str, v: &str, key: &str| {
        let (u, v) = if kind.directed || u <= v {
            (u, v)
        } else {
            (v, u)
        };
        (u.to_string(), v.to_string(), key.to_string())
    };
    let set = |bag: &mut Bag, key: &str, value: &Option<Value>| match value {
        Some(value) => drop(bag.insert(key.into(), value.clone())),
        None => drop(bag.remove(key)),
    };
    for (conflict, made) in decisions {
        match (conflict, made) {
            (Conflict::Edge { ours, theirs, .. }, Resolution::Weight(made))
                if [ours, theirs].contains(&made) => {}
            (Conflict::Attribute { ours, theirs, .. }, Resolution::Value(made))
                if [ours, theirs].contains(&made) => {}
            (Conflict::Edge { u, v, .. }, Resolution::Weight(weight)) => {
                let link = link(u, v, "");
                out.links.get(&link)?;
                match weight {
                    Some(weight) => out.links.get_mut(&link)?.0 = *weight,
                    None => drop(out.links.remove(&link)),
                }
            }
            (
                Conflict::Attribute {
                    u, v: Some(v), key, ..
                },
                Resolution::Value(value),
            ) => {
                if kind.multi {
                    // The record can be that of either side.
                    return None;
                }
                set(&mut out.links.get_mut(&link(u, v, ""))?.1, key, value);
            }
            (
                Conflict::Attribute {
                    u, v: None, key, ..
                },
                Resolution::Value(value),
            ) => {
                set(out.nodes.get_mut(u)?, key, value);
            }
            _ => {}
        }
    }
    Some(match kind.nodes {
        Nodes::Implied => out.with_implied_nodes(),
        _ => out,
    })
}

/// A merge with random decisions is made again on other versions, with the commits before and after it:
/// beside everything (also when an older version is amended), after what it has merged (also when
/// others have published first), on what it has merged itself, and where that was taken back.
#[test]
fn a_merge_is_made_again_with_what_it_has_decided() {
    let (mut settled, mut asked, mut undone) = (0, [0; 2], 0);
    for kind in kinds() {
        for seed in seeds(1_000) {
            let mut rng = Rng::new(seed);
            let base = grown(&mut rng, kind);
            let at_base = commit(&empty(kind), &base);
            let edits = 2 + rng.below(6);
            let end = edited(&mut rng, &base, kind, edits);
            let mut a = at_base.clone();
            let steps = 1 + rng.below(3);
            for _ in 1..steps {
                a = commit(&a, &between(&mut rng, &content(&a), &end, kind));
            }
            let a = commit(&a, &end);
            let edits = 2 + rng.below(6);
            let b = commit(&at_base, &edited(&mut rng, &base, kind, edits));
            let mut decisions = Vec::new();
            let rule = MergeOptions::from(kind.nodes).with_resolver(|conflict| {
                let made = decided(&mut rng, conflict);
                decisions.push((conflict.clone(), made.clone()));
                Ok(made)
            });
            let merged = merge_with(&a, &b, "settled", None, rule).unwrap();
            if decisions.is_empty() {
                continue;
            }
            settled += 1;
            let later = edited(&mut rng, &content(&merged), kind, 2);
            let tip = commit(&merged, &later);
            let context = format!(
                "{kind:?}, seed {seed}, {steps} steps\nbase {base:?}\na {:?}\nb {:?}\n{decisions:#?}",
                content(&a),
                content(&b)
            );

            let more = |on: &Snapshot| commit(on, &beside(&content(on), kind));
            let elsewhere = more(&at_base);
            let news = diff(&at_base, &elsewhere).unwrap();
            let amended = amend_with(&tip, at_base.version_id(), &news, "", kind.nodes);
            let mut results = vec![
                ("amend", amended, beside(&later, kind)),
                (
                    "beside",
                    rebase_with(&tip, &elsewhere, kind.nodes),
                    beside(&later, kind),
                ),
                (
                    "after",
                    rebase_with(&tip, &more(&b), kind.nodes),
                    beside(&later, kind),
                ),
                ("on", rebase_with(&tip, &b, kind.nodes), later.clone()),
            ];
            if seed % 20 == 0 {
                // (Every file is written to the disk, so not each time.)
                let (_dir, repo) = Scratch::new();
                let start = repo.publish("main", &at_base, None).unwrap().commit_id();
                let theirs = repo.publish("main", &b, Some(start)).unwrap();
                repo.publish("main", &more(&b), Some(theirs.commit_id()))
                    .unwrap();
                let published = repo.publish_with("main", &tip, Some(start), kind.nodes);
                results.push(("publish", published, beside(&later, kind)));
            }
            for (name, result, expected) in results {
                match result {
                    Ok(moved) => assert_eq!(content(&moved), expected, "{name}\n{context}"),
                    // Decisions can contradict each other, so that nothing gives the same from the other side.
                    Err(Error::ReplayConflict { .. }) if !["amend", "beside"].contains(&name) => {
                        asked[usize::from(steps > 1)] += 1;
                    }
                    Err(e) => panic!("{name}: {e}\n{context}"),
                }
            }

            // What others have taken back stays taken back.
            let back = commit(&b, &beside(&base, kind));
            let Some(expected) = with_own(&content(&a), &decisions, kind) else {
                continue;
            };
            let moved = rebase_with(&merged, &back, kind.nodes)
                .unwrap_or_else(|e| panic!("undone: {e}\n{context}"));
            assert_eq!(
                content(&moved),
                beside(&expected, kind),
                "undone\n{context}"
            );
            undone += 1;
        }
    }
    assert!(
        settled > 1_000 / ONE_IN && undone > settled / 3,
        "{settled}, {undone}"
    );
    let [once, often] = asked;
    assert!(
        once * 50 < settled && often * 3 < settled,
        "{asked:?} questions for {settled} merges"
    );
}

/// A value of a node or a link: an attribute, the weight, or everything that a parallel edge has.
type Spot = (String, Option<LinkId>, String);

/// The values in a version.
fn spots(world: &World, kind: Kind) -> BTreeMap<Spot, Value> {
    let mut out = BTreeMap::new();
    for (id, bag) in &world.nodes {
        let bag = bag.iter();
        out.extend(bag.map(|(k, v)| ((id.clone(), None, k.clone()), v.clone())));
    }
    for (link, (weight, bag)) in &world.links {
        let spot = |k: &str| (String::new(), Some(link.clone()), k.to_string());
        if kind.multi {
            out.insert(spot(""), Value::from(format!("{weight} {bag:?}")));
            continue;
        }
        out.insert(spot("weight of the link"), Value::Int(*weight as i64));
        out.extend(bag.iter().map(|(k, v)| (spot(k), v.clone())));
    }
    out
}

/// The nodes and links that a conflict is about, by their IDs.
fn concerned(conflict: &Conflict) -> Vec<String> {
    let link = |u: &str, v: &str| match u <= v {
        true => format!("{u} {v}"),
        false => format!("{v} {u}"),
    };
    match conflict {
        Conflict::Edge { u, v, .. }
        | Conflict::Attribute { u, v: Some(v), .. }
        | Conflict::MissingAttributeTarget { u, v: Some(v), .. }
        | Conflict::AttributesInUse { u, v: Some(v), .. } => vec![link(u, v)],
        Conflict::MissingEndpoint { u, v, node } => vec![link(u, v), node.clone()],
        Conflict::NodeInUse { node, edges } => {
            let edges = edges.iter().map(|(u, v)| link(u, v));
            edges.chain([node.clone()]).collect()
        }
        Conflict::Attribute { u, .. }
        | Conflict::MissingAttributeTarget { u, .. }
        | Conflict::AttributesInUse { u, .. } => vec![u.clone()],
        other => panic!("{other:?}"),
    }
}

/// Whether a question names a value: that is what an answer is about. That a link is there is the weight that it
/// has.
fn is_named(question: &Conflict, (id, link, key): &Spot, multi: bool) -> bool {
    let weight = Some("weight of the link");
    let is_link = |u: &str, v: &str, k: Option<&str>| {
        link.as_ref().is_some_and(|(a, b, parallel)| {
            let is_key = k.is_none_or(|k| k == if multi { parallel } else { key });
            is_key
                && ((a, b) == (&u.to_string(), &v.to_string()) || (b, a) == (&u.into(), &v.into()))
        })
    };
    match question {
        Conflict::Edge { u, v, .. } => is_link(u, v, weight),
        Conflict::MissingEndpoint { u, v, .. } => is_link(u, v, None),
        Conflict::NodeInUse { edges, .. } => edges.iter().any(|(u, v)| is_link(u, v, None)),
        Conflict::Attribute { u, v, key: k, .. } => match v {
            Some(v) => is_link(u, v, Some(k)),
            None => u == id && k == key,
        },
        Conflict::MissingAttributeTarget { u, v, key: k } => match v {
            Some(v) => is_link(u, v, Some(k)) || is_link(u, v, weight),
            None => u == id && k == key,
        },
        Conflict::AttributesInUse { u, v, keys } => match v {
            Some(v) => keys.iter().any(|k| is_link(u, v, Some(k))) || is_link(u, v, weight),
            None => u == id && keys.contains(key),
        },
        other => panic!("{other:?}"),
    }
}

/// Whether a question is about the same value as one that a merge has decided, with the same on both sides, or
/// with what the merge has merged against a commit before it. (A value that the merge has made itself, a 9 or
/// nothing, can meet something new.)
fn asks_again(known: &Conflict, question: &Conflict, directed: bool) -> bool {
    fn is_same<T: PartialEq>(known: [&Option<T>; 2], sides: [&Option<T>; 2], own: bool) -> bool {
        known == sides || (known[1].is_some() && known[1] == sides[0] && !own)
    }
    let ends = |conflict: &Conflict| match conflict {
        Conflict::Edge { u, v, .. } | Conflict::Attribute { u, v: Some(v), .. } => {
            directed.then(|| (u.clone(), v.clone()))
        }
        _ => None,
    };
    if concerned(known) != concerned(question) || ends(known) != ends(question) {
        return false;
    }
    match (known, question) {
        (
            Conflict::Edge {
                ours: a, theirs: b, ..
            },
            Conflict::Edge { ours, theirs, .. },
        ) => is_same([a, b], [ours, theirs], matches!(theirs, None | Some(9))),
        (
            Conflict::Attribute {
                key: k,
                ours: a,
                theirs: b,
                ..
            },
            Conflict::Attribute {
                key, ours, theirs, ..
            },
        ) => {
            let is_own = match theirs {
                Some(Value::Map(record)) => record.get("weight") == Some(&Value::Int(9)),
                value => matches!(value, None | Some(Value::Int(9))),
            };
            k == key && is_same([a, b], [ours, theirs], is_own)
        }
        _ => false,
    }
}

/// How often a merge that is made again has had to be more than a merge of its two versions.
#[derive(Debug, Default)]
struct Kept {
    made: usize,
    asked: usize,
    /// Values that a merge of the two would not give, those that the other side has taken back, and those that
    /// the merge has made itself.
    decided: usize,
    taken_back: usize,
    own: usize,
    /// Values of something about which the caller has decided, but not about them.
    beside: usize,
    /// Nodes with everything around them.
    nodes: usize,
}

/// Rebases `merged`, a merge of `theirs`, and compares each value with the definition: it is what it was if both
/// sides have what they had. That is the version that the merge is made on, and the other side: what it brings of
/// `theirs`, or what the new base has made of that already, and the base before. If neither side had it, the merge
/// changes it again.
/// Everything else is what a merge of the two versions gives. Returns the new merge.
fn made_again(
    [merged, theirs, onto]: [&Snapshot; 3],
    kind: Kind,
    context: &str,
    rng: &mut Rng,
    kept: &mut Kept,
) -> Snapshot {
    let (mut asked, mut questions) = (BTreeSet::new(), Vec::new());
    let options = MergeOptions::from(kind.nodes).with_resolver(|conflict| {
        asked.extend(concerned(conflict));
        questions.push(conflict.clone());
        Ok(decided(rng, conflict))
    });
    let moved = rebase_with(merged, onto, options);
    let parent = |s: &Snapshot| s.ancestor(s.parent_id().unwrap()).unwrap();
    let ours = parent(merged);
    let context = &format!(
        "{context}\nours {:?}\ntheirs {:?}\nmade {:?}\nonto {:?}",
        content(&ours),
        content(theirs),
        content(merged),
        content(onto)
    );
    let moved = moved.unwrap_or_else(|e| panic!("{e} in {context}\n{questions:#?}"));
    let tip = parent(&moved);
    // Nobody is asked about a value once more, as long as its nodes are there, and its link if it was: not in the
    // merge, and not in a commit before it that meets what was merged.
    let known = merge_with(&ours, theirs, "", None, kind.nodes);
    let known_conflicts = known.map_or_else(conflicts, |_| Vec::new());
    for known in &known_conflicts {
        let has = |id: &str| {
            let versions = [&ours, theirs, onto, &tip];
            versions.iter().all(|version| version.has_node(id))
        };
        let has_nodes = match known {
            Conflict::Edge { u, v, .. } => has(u) && has(v),
            Conflict::Attribute { u, v: Some(v), .. } => {
                let has_link = |s: &Snapshot| kind.multi || s.has_edge(u, v);
                has(u) && has(v) && has_link(&ours) == has_link(&tip)
            }
            Conflict::Attribute { u, v: None, .. } => has(u),
            _ => false,
        };
        for question in questions.iter().filter(|_| has_nodes) {
            let is_again = asks_again(known, question, kind.directed);
            assert!(!is_again, "{question} after {known} in {context}");
        }
    }
    let first = || ours_of(kind);
    let commits = moved.depth() - onto.depth();
    let line = merged.timeline();
    let (base, ..) = line[line.len() - 1 - commits as usize];
    let base = merged.ancestor(base).unwrap();
    let before = merge_with(&base, theirs, "", None, first()).unwrap();
    let before = content(&before);
    let values_before = spots(&before, kind);
    let other = merge_with(onto, theirs, "", None, first()).unwrap();
    let plain = merge_with(&tip, theirs, "", None, first()).unwrap();
    let plain_then = merge_with(&ours, theirs, "", None, first()).unwrap();
    let plain_then = spots(&content(&plain_then), kind);
    kept.made += 1;
    kept.asked += usize::from(!asked.is_empty());

    let changes = merge_changes_with(&tip, theirs, kind.nodes).unwrap();
    let mut brought = BTreeSet::new();
    let link = |u: &str, v: &str, k: &str| match kind.multi {
        true => (
            String::new(),
            Some((u.into(), v.into(), k.into())),
            String::new(),
        ),
        false => (
            String::new(),
            Some((u.into(), v.into(), String::new())),
            k.into(),
        ),
    };
    let weight = "weight of the link";
    brought.extend(
        changes
            .added_edges
            .iter()
            .map(|(u, v, _)| link(u, v, weight)),
    );
    brought.extend(
        changes
            .removed_edges
            .iter()
            .map(|(u, v, _)| link(u, v, weight)),
    );
    brought.extend(
        changes
            .weight_changes
            .iter()
            .map(|(u, v, ..)| link(u, v, weight)),
    );
    brought.extend(
        changes
            .edge_attr_changes
            .iter()
            .map(|(u, v, k, ..)| link(u, v, k)),
    );
    let of_nodes = changes.node_attr_changes.iter();
    brought.extend(of_nodes.map(|(id, k, ..)| (id.to_string(), None, k.to_string())));

    let worlds = [&ours, theirs, merged, &tip, &other, &plain, &moved].map(content);
    let all =
        [&ours, theirs, merged, &tip, &other, &plain, &moved].map(|s| spots(&content(s), kind));
    // A value is one by itself if what can have it is there in all versions.
    let is_there = |spot: &Spot| match spot {
        (id, None, _) => worlds.iter().all(|w| w.nodes.contains_key(id)),
        (_, Some(link), _) => {
            let ends = [&link.0, &link.1];
            let has_ends = |w: &World| ends.iter().all(|id| w.nodes.contains_key(*id));
            worlds
                .iter()
                .all(|w| has_ends(w) && (kind.multi || w.links.contains_key(link)))
        }
    };
    let is_asked = |spot: &Spot| match spot {
        (id, None, _) => asked.contains(id),
        (_, Some((u, v, _)), _) => {
            let link = if u <= v {
                format!("{u} {v}")
            } else {
                format!("{v} {u}")
            };
            [u, v, &link].iter().any(|x| asked.contains(*x))
        }
    };
    // Otherwise it is as it was if that is so of what can have it, too, and that is there if the value is. An
    // attribute that has gone with its link says nothing about one that stays.
    let nodes = changes.added_nodes.iter().chain(&changes.removed_nodes);
    let nodes: BTreeSet<String> = nodes.map(|id| id.to_string()).collect();
    let is_alike = |spot: &Spot| {
        let [ours, _, made, tip, other, _, moved] = &worlds;
        let has = |w: &World, id: &String| w.nodes.contains_key(id);
        let ends = match spot {
            (id, None, _) => vec![id],
            (_, Some(link), _) => vec![&link.0, &link.1],
        };
        let mut nodes_alike = ends.iter().map(|id| {
            let is_brought = nodes.contains(*id);
            has(tip, id) == has(ours, id) && (is_brought || has(other, id) == has(&before, id))
        });
        let has_nodes = |w: &World| ends.iter().all(|id| has(w, id));
        let (links_alike, has_link) = match spot {
            (_, Some(link), key) if !kind.multi => {
                let has = |w: &World| w.links.contains_key(link);
                let spot = (String::new(), Some(link.clone()), weight.to_string());
                let is_brought = brought.contains(&spot);
                let alike = has(tip) == has(ours) && (is_brought || has(other) == has(&before));
                let has_link = match key == weight {
                    true => has(moved) || !has(made),
                    false => has(moved) == has(made),
                };
                (alike, has_link)
            }
            _ => (true, true),
        };
        // An answer about one of its edges can keep a node, with everything at it.
        let is_near = |x: &String| ends.iter().any(|id| x.split(' ').any(|x| x == *id));
        let is_entity = kind.nodes == Nodes::Explicit;
        links_alike
            && has_link
            && !asked.iter().any(is_near)
            && (!is_entity || (nodes_alike.all(|x| x) && has_nodes(moved)))
    };
    let everything: BTreeSet<&Spot> = all.iter().flat_map(|values| values.keys()).collect();
    // What can have the value is there in the merge, then and now. If the other side did not have it, then it does
    // not have it now, either.
    let has_node = |w: &World, id: &String| w.nodes.contains_key(id);
    let ends_of = |spot: &Spot| match spot {
        (id, None, _) => vec![id.clone()],
        (_, Some(link), _) => vec![link.0.clone(), link.1.clone()],
    };
    let has_link = |w: &World, spot: &Spot| match spot {
        (_, Some(link), key) if key != weight => kind.multi || w.links.contains_key(link),
        _ => true,
    };
    let can_have = |w: &World, spot: &Spot| {
        let ids = ends_of(spot);
        ids.iter().all(|id| has_node(w, id)) && has_link(w, spot)
    };
    // (A node that follows from its edges is nothing that a side can lack: it does not have them then.)
    let is_entity = kind.nodes == Nodes::Explicit;
    let has_come = |spot: &Spot| {
        let [_, theirs, _, _, other, ..] = &worlds;
        let is_new = |has: &dyn Fn(&World) -> bool| !has(&before) && !has(theirs) && has(other);
        let ends = ends_of(spot);
        let mut nodes = ends.iter().filter(|_| is_entity);
        nodes.any(|id| is_new(&|w| has_node(w, id))) || is_new(&|w| has_link(w, spot))
    };
    let lacks = |w: &World, spot: &Spot| match is_entity {
        true => !can_have(w, spot),
        false => !has_link(w, spot),
    };
    let has_place = |spot: &Spot| {
        let [_, _, made, _, _, _, moved] = &worlds;
        can_have(made, spot) && can_have(moved, spot) && !has_come(spot)
    };
    for spot in everything {
        let [o, mut t, m, x, s, p, r] = [0, 1, 2, 3, 4, 5, 6].map(|i| all[i].get(spot));
        // What the base lacks, the merge has seen in the version merged.
        if !brought.contains(spot) && (!lacks(&before, spot) || lacks(&worlds[1], spot)) {
            t = values_before.get(spot);
        }
        let has_seen = [t, values_before.get(spot), all[1].get(spot)].contains(&s);
        let as_it_was = x == o && (brought.contains(spot) || (has_seen && !has_come(spot)));
        let is_named = |all: &[Conflict]| all.iter().any(|q| is_named(q, spot, kind.multi));
        // An answer about something of a link, or of one of its ends, can decide whether it is there.
        let is_same = r.is_some() == m.is_some() || spot.2 != weight || !is_asked(spot);
        if m != o && m != t && has_place(spot) && is_same && !is_named(&questions) {
            // What the merge has made itself is there, or somebody has been asked about it.
            assert_eq!(
                r, m,
                "{spot:?}, made by the merge in {context}\nnow on {:?}\nother side {:?}\nmoved {:?}\n{questions:#?}",
                worlds[3], worlds[4], worlds[6]
            );
        }
        if is_asked(spot) {
            let mut named = [is_named(&known_conflicts), is_named(&questions)];
            named[0] |= m != plain_then.get(spot);
            if named == [true, false] && as_it_was && is_entity && has_place(spot) && is_same {
                kept.beside += 1;
                assert_eq!(
                    r, m,
                    "{spot:?} beside {questions:#?} of {context}\nnow on {:?}\nother side {:?}\nmoved {:?}",
                    worlds[3], worlds[4], worlds[6]
                );
            }
            continue;
        }
        if !is_there(spot) && !(as_it_was && is_alike(spot)) {
            continue;
        }
        let expected = if as_it_was {
            kept.decided += usize::from(m != p);
            m
        } else if m != o && m != t && (p == o || p == m) {
            kept.own += 1;
            m
        } else {
            kept.taken_back += usize::from(m == t && p != t);
            p
        };
        assert_eq!(
            r, expected,
            "{spot:?} of {context}\nnow on {:?}\nother side {:?}\nmoved {:?}",
            worlds[3], worlds[4], worlds[6]
        );
    }

    // A node with everything around it, if all of that is as it was.
    let around = |w: &World, id: &str| {
        let links: BTreeMap<LinkId, (u64, Bag)> = w
            .links_at(id)
            .map(|(link, state)| (link.clone(), state.clone()))
            .collect();
        (w.nodes.get(id).cloned(), links)
    };
    let ids: BTreeSet<&String> = worlds.iter().flat_map(|w| w.nodes.keys()).collect();
    let is_same = |id: &str| {
        let near = |w: &World| -> Vec<String> {
            let links = w
                .links_at(id)
                .flat_map(|((u, v, _), _)| [u.clone(), v.clone()]);
            links.collect()
        };
        let mut near: BTreeSet<String> = worlds.iter().flat_map(near).collect();
        near.insert(id.to_string());
        near.iter().all(|id| {
            let [ours, theirs, _, tip, other, ..] = &worlds;
            around(tip, id) == around(ours, id)
                && around(other, id) == around(theirs, id)
                && around(other, id) == around(&before, id)
                && !asked.iter().any(|x| x.split(' ').any(|x| x == id))
        })
    };
    for id in ids {
        if is_same(id) {
            kept.nodes += 1;
            assert_eq!(
                around(&worlds[6], id),
                around(&worlds[2], id),
                "{id} of {context}\nmoved {:?}",
                worlds[6]
            );
        }
    }
    moved
}

fn ours_of<'r>(kind: Kind) -> MergeOptions<'r> {
    ours().with_nodes(kind.nodes)
}

/// A merge with random decisions on any other version, and what comes out on yet another one.
#[test]
fn a_merge_made_again_equals_its_definition() {
    let mut kept = Kept::default();
    for kind in kinds() {
        for seed in seeds(3_000) {
            let mut rng = Rng::new(seed);
            let base = grown(&mut rng, kind);
            let at_base = commit(&empty(kind), &base);
            // Two lines of commits, on which nothing comes and goes again.
            let line = |rng: &mut Rng| {
                let edits = 2 + rng.below(6);
                let end = edited(rng, &base, kind, edits);
                let mut versions = vec![at_base.clone()];
                for _ in 0..rng.below(3) {
                    let on = versions.last().unwrap();
                    versions.push(commit(on, &between(rng, &content(on), &end, kind)));
                }
                versions.push(commit(versions.last().unwrap(), &end));
                versions
            };
            let (left, right) = (line(&mut rng), line(&mut rng));
            let theirs = right.last().unwrap();
            let mut is_settled = false;
            let rule = MergeOptions::from(kind.nodes).with_resolver(|conflict| {
                is_settled = true;
                Ok(decided(&mut rng, conflict))
            });
            let mut merged = merge_with(left.last().unwrap(), theirs, "", None, rule).unwrap();
            if !is_settled {
                continue;
            }
            let mut from: Vec<Snapshot> = left.iter().chain(&right).cloned().collect();
            for round in 0..2 {
                let any = rng.below(from.len() as u64) as usize;
                let on = &from[if rng.below(2) == 0 {
                    any
                } else {
                    from.len() - 1
                }];
                let mut next = content(on);
                if rng.below(2) == 0 {
                    next = between(&mut rng, &next, &base, kind); // something is taken back
                }
                let edits = rng.below(3);
                let onto = commit(on, &edited(&mut rng, &next, kind, edits));
                let context = format!("{kind:?}, seed {seed}, round {round}");
                let versions = [&merged, theirs, &onto];
                merged = made_again(versions, kind, &context, &mut rng, &mut kept);
                from = vec![onto];
            }
        }
    }
    let Kept {
        made,
        asked,
        decided,
        taken_back,
        own,
        beside,
        nodes,
    } = kept;
    println!("{kept:?}");
    assert!(
        asked < made && decided > 0 && taken_back > 0 && own > 0 && beside > 0 && nodes > 0,
        "{kept:?}"
    );
}

/// Lines of commits that merge each other, with any decisions about their conflicts.
struct Story {
    all: Vec<Snapshot>,
    /// What each merge has merged.
    merged: BTreeMap<VersionId, Snapshot>,
    tip: Snapshot,
}

fn any_rule(rng: &mut Rng, kind: Kind) -> MergeOptions<'_> {
    MergeOptions::from(kind.nodes).with_resolver(|conflict| Ok(decided(rng, conflict)))
}

impl Story {
    fn new(rng: &mut Rng, kind: Kind) -> Story {
        // Nodes get their places in any order.
        let mut root = empty(kind).branch();
        let mut ids = ["a", "b", "c", "d", "z"];
        rng.shuffle(&mut ids);
        root.add_nodes(ids).unwrap();
        root.commit("");
        root.remove_nodes(ids).unwrap();
        let base = commit(&root.commit(""), &grown(rng, kind));
        let mut story = Story {
            all: vec![base.clone()],
            merged: BTreeMap::new(),
            tip: base.clone(),
        };
        let mut lines = [base.clone(), base.clone(), base];
        for _ in 0..5 + rng.below(6) {
            let i = rng.below(3) as usize;
            let made = if rng.below(5) < 3 {
                let next = story.change(rng, &lines[i], kind);
                commit(&lines[i], &next)
            } else {
                let theirs = lines[(i + 1 + rng.below(2) as usize) % 3].clone();
                let message = format!("merges {:?}", content(&theirs));
                let rule = any_rule(rng, kind);
                let made = merge_with(&lines[i], &theirs, &message, None, rule).unwrap();
                story.merged.insert(made.version_id(), theirs);
                made
            };
            story.all.push(made.clone());
            lines[i] = made;
        }
        story.tip = lines[0].clone();
        story
    }

    /// What a commit makes of a version: something new, or some of what another version has.
    fn change(&self, rng: &mut Rng, on: &Snapshot, kind: Kind) -> World {
        let now = content(on);
        match rng.below(3) {
            0 => {
                let other = content(rng.pick(&self.all));
                between(rng, &now, &other, kind)
            }
            _ => {
                let edits = 1 + rng.below(4);
                edited(rng, &now, kind, edits)
            }
        }
    }

    /// Another version for the commits: any one, or a merge of two, and some changes.
    fn onto(&self, rng: &mut Rng, kind: Kind) -> Snapshot {
        let mut on = rng.pick(&self.all).clone();
        if rng.below(3) == 0 {
            let theirs = rng.pick(&self.all).clone();
            on = merge_with(&on, &theirs, "", None, any_rule(rng, kind)).unwrap();
        }
        let next = self.change(rng, &on, kind);
        commit(&on, &next)
    }
}

/// Rebases a version on one of its own line, or on the one that it was made on, with something new that nothing
/// else has to do with. Everything comes out as it was, and there is nothing to ask.
fn comes_out_again(snapshot: &Snapshot, on: &Snapshot, kind: Kind, context: &str) {
    let news = commit(on, &beside(&content(on), kind));
    let line = snapshot.timeline().into_iter().map(|(id, _, message)| {
        let version = content(&snapshot.ancestor(id).unwrap());
        format!("{message}\n  {version:?}\n")
    });
    let line: String = line.collect();
    let again = rebase_with(snapshot, &news, kind.nodes)
        .unwrap_or_else(|e| panic!("{e} in {context}\non {:?}\n{line}", content(on)));
    assert_eq!(
        content(&again),
        beside(&content(snapshot), kind),
        "{context}\non {:?}\n{line}",
        content(on)
    );
}

/// Whatever has been merged into what, and whatever has been decided about it: a history comes out as it was
/// beside something new. So does what a rebase on any other version makes of it, with any answers.
#[test]
fn histories_with_merges_come_out_again() {
    let mut merges = 0;
    for kind in kinds() {
        for seed in seeds(600) {
            let mut rng = Rng::new(seed);
            let story = Story::new(&mut rng, kind);
            let context = format!("{kind:?}, seed {seed}");
            let line = story.tip.timeline();
            let from = line.len() as u64 - 3;
            let (id, ..) = line[3 + rng.below(from.max(1)) as usize - usize::from(from == 0)];
            let from = story.tip.ancestor(id).unwrap();
            comes_out_again(&story.tip, &from, kind, &context);
            let onto = story.onto(&mut rng, kind);
            let moved = rebase_with(&story.tip, &onto, any_rule(&mut rng, kind));
            let moved = moved.unwrap_or_else(|e| panic!("{e} in {context}, moved"));
            comes_out_again(&moved, &onto, kind, &format!("{context}, moved"));
            merges += line
                .iter()
                .filter(|(id, ..)| story.merged.contains_key(id))
                .count();
        }
    }
    assert!(merges > 1_000 / ONE_IN, "{merges}");
}

/// What a question about one value was about: the value, what both sides had, and what the answer has made of it.
type Settled = (Spot, [Option<Value>; 2], Option<Value>);

fn settled(conflict: &Conflict, made: &Resolution, kind: Kind) -> Option<Settled> {
    let link = |u: &str, v: &str, key: &str| {
        let (u, v) = if kind.directed || u <= v {
            (u, v)
        } else {
            (v, u)
        };
        Some((u.to_string(), v.to_string(), key.to_string()))
    };
    // A parallel edge is a map with its weight and its attributes, and here a text.
    let value = |value: &Option<Value>| match value {
        Some(Value::Map(record)) if kind.multi => {
            let weight = match record.get("weight") {
                Some(Value::Int(weight)) => *weight,
                other => panic!("{other:?}"),
            };
            let bag = match record.get("attrs") {
                Some(Value::Map(attrs)) => bag_of(attrs),
                _ => Bag::new(),
            };
            Some(Value::from(format!("{weight} {bag:?}")))
        }
        value => value.clone(),
    };
    let (spot, sides) = match conflict {
        Conflict::Edge {
            u, v, ours, theirs, ..
        } => {
            let sides = [ours, theirs].map(|weight| weight.map(|w| Value::Int(w as i64)));
            let weight = "weight of the link".to_string();
            ((String::new(), link(u, v, ""), weight), sides)
        }
        Conflict::Attribute {
            u,
            v,
            key,
            ours,
            theirs,
            ..
        } => {
            let spot = match v {
                Some(v) if kind.multi => (String::new(), link(u, v, key), String::new()),
                Some(v) => (String::new(), link(u, v, ""), key.clone()),
                None => (u.clone(), None, key.clone()),
            };
            (spot, [ours, theirs].map(value))
        }
        _ => return None,
    };
    let made = match made {
        Resolution::Ours => sides[0].clone(),
        Resolution::Theirs => sides[1].clone(),
        Resolution::Weight(weight) => weight.map(|w| Value::Int(w as i64)),
        Resolution::Value(made) => value(made),
        other => panic!("{other:?}"),
    };
    Some((spot, sides, made))
}

/// One commit of a history and what a rebase has made of it.
struct Step {
    /// The version before it, the one that it has merged and itself, then and now.
    old: [BTreeMap<Spot, Value>; 2],
    new: [BTreeMap<Spot, Value>; 2],
    theirs: Option<Snapshot>,
    /// What a merge of the two comes to now where the first one wins every conflict.
    plain: Option<BTreeMap<Spot, Value>>,
    worlds: [World; 2],
}

/// Random histories on any other version, with any answers. The answers of the caller stand. What nobody has known
/// does not go without a question. And what the caller has decided against does not come back.
#[test]
fn answers_stand_and_nothing_goes_without_a_question() {
    let mut counts = [0; 3];
    for kind in kinds() {
        for seed in seeds(1_000) {
            let mut rng = Rng::new(seed);
            let story = Story::new(&mut rng, kind);
            let onto = story.onto(&mut rng, kind);
            let mut answers = Vec::new();
            let rule = MergeOptions::from(kind.nodes).with_resolver(|conflict| {
                let made = decided(&mut rng, conflict);
                answers.push((conflict.clone(), made.clone()));
                Ok(made)
            });
            let moved = rebase_with(&story.tip, &onto, rule).unwrap();
            let commits = (moved.depth() - onto.depth()) as usize;
            let versions = |tip: &Snapshot| -> Vec<Snapshot> {
                let line = tip.timeline();
                let line = line[line.len() - 1 - commits..].iter();
                line.map(|(id, ..)| tip.ancestor(*id).unwrap()).collect()
            };
            let (old, new) = (versions(&story.tip), versions(&moved));
            let told = |line: &[Snapshot]| -> String {
                let line = line.iter().map(|s| format!("  {:?}\n", content(s)));
                line.collect()
            };
            let merged = old.iter().filter_map(|s| {
                let theirs = story.merged.get(&s.version_id())?;
                Some(format!("  {:?}\n", content(theirs)))
            });
            let context = format!(
                "{kind:?}, seed {seed}\nthen\n{}now\n{}merged\n{}{answers:#?}",
                told(&old),
                told(&new),
                merged.collect::<String>()
            );
            let values = |s: &Snapshot| spots(&content(s), kind);
            let first = |base: &Snapshot, theirs: &Snapshot| {
                merge_with(base, theirs, "", None, ours_of(kind)).unwrap()
            };
            let steps = (1..=commits).map(|i| {
                let theirs = story.merged.get(&old[i].version_id());
                Step {
                    old: [&old[i - 1], &old[i]].map(values),
                    new: [&new[i - 1], &new[i]].map(values),
                    theirs: theirs.cloned(),
                    plain: theirs.map(|theirs| values(&first(&new[i - 1], theirs))),
                    worlds: [&old[i], &new[i]].map(content),
                }
            });
            let steps: Vec<Step> = steps.collect();
            // What the other sides had, then and now, with their history.
            let others = steps.iter().filter_map(|step| step.theirs.as_ref());
            let others = others.flat_map(|theirs| {
                let is_past = |v: &&Snapshot| merge_bases(theirs, v).unwrap() == [v.version_id()];
                let past = story.all.iter().filter(is_past).cloned();
                past.chain([first(&old[0], theirs), first(&onto, theirs)])
                    .collect::<Vec<_>>()
            });
            let others: Vec<BTreeMap<Spot, Value>> = others.map(|side| values(&side)).collect();
            let questions: Vec<Settled> = answers
                .iter()
                .filter_map(|(conflict, made)| settled(conflict, made, kind))
                .collect();
            let is_asked = |spot: &Spot| {
                let near = match spot {
                    (id, None, _) => vec![id.clone()],
                    (_, Some((u, v, _)), _) => vec![u.clone(), v.clone()],
                };
                let mut asked = answers.iter().flat_map(|(conflict, _)| concerned(conflict));
                asked.any(|of| of.split(' ').any(|id| near.iter().any(|x| x == id)))
            };

            // Another answer can keep an element that one has decided against.
            let is_only_answer = |(id, link, _): &Spot| {
                let of = link.as_ref().map(|(u, v, _)| match u <= v {
                    true => format!("{u} {v}"),
                    false => format!("{v} {u}"),
                });
                let of = of.unwrap_or_else(|| id.clone());
                let about = answers.iter().filter(|(c, _)| concerned(c).contains(&of));
                about.count() == 1
            };

            for (i, step) in steps.iter().enumerate() {
                let known = |spot: &Spot, value: &Value| {
                    let line = steps.iter().flat_map(|step| &step.old);
                    let mut all = line.chain(&others);
                    all.any(|version| version.get(spot) == Some(value))
                };
                // Nothing goes without a question that is nowhere in the history then.
                for (spot, value) in &step.new[0] {
                    // The version merged can have removed it itself.
                    let plain = step.plain.as_ref().unwrap_or(&step.new[0]);
                    let is_there = step.new[1].get(spot) == Some(value);
                    if is_there || plain.get(spot) != Some(value) || known(spot, value) {
                        continue;
                    }
                    counts[0] += 1;
                    assert!(is_asked(spot), "{spot:?} went in step {i} of {context}");
                }
                // The answer about a value in a merge is what comes out.
                let Some(theirs) = &step.theirs else { continue };
                let theirs = values(theirs);
                for (spot, [a, b], made) in &questions {
                    let is_here = step.new[0].get(spot) == a.as_ref()
                        && [theirs.get(spot), step.old[1].get(spot)].contains(&b.as_ref());
                    // The same can have been asked about another commit.
                    let others = steps.iter().enumerate().filter(|(j, _)| *j != i);
                    let mut others = others.map(|(_, step)| step);
                    let is_elsewhere = others.any(|step| {
                        let theirs = step.theirs.as_ref().map(values).unwrap_or_default();
                        let sides = [&step.old[1], &step.new[0], &theirs];
                        sides.iter().any(|v| v.get(spot) == b.as_ref())
                    });
                    let twice = questions.iter().filter(|(other, ..)| other == spot).count() > 1;
                    let has_place = |w: &World| match spot {
                        (id, None, _) => w.nodes.contains_key(id),
                        (_, Some(link), key) if !kind.multi && key != "weight of the link" => {
                            w.links.contains_key(link)
                        }
                        (_, Some(link), _) => {
                            w.nodes.contains_key(&link.0) && w.nodes.contains_key(&link.1)
                        }
                    };
                    let is_kept = made.is_none() && !is_only_answer(spot);
                    let stands = is_here && !is_elsewhere && !twice && !is_kept;
                    if !stands || !has_place(&step.worlds[1]) {
                        continue;
                    }
                    counts[1] += 1;
                    assert_eq!(
                        step.new[1].get(spot),
                        made.as_ref(),
                        "{spot:?} in step {i} of {context}"
                    );
                }
            }

            // What only the new base has, and the caller has decided against, is not there in the end.
            let of_onto = values(&onto);
            let last = values(&moved);
            let mut refused: BTreeMap<&Spot, &Value> = BTreeMap::new();
            for (spot, sides, made) in &questions {
                match (sides, made) {
                    ([Some(value), None], None) => drop(refused.insert(spot, value)),
                    _ => drop(refused.remove(spot)),
                }
            }
            refused.retain(|spot, _| is_only_answer(spot));
            for (spot, value) in refused {
                let line = steps.iter().flat_map(|step| &step.old);
                let theirs = steps
                    .iter()
                    .filter_map(|step| step.theirs.as_ref().map(values));
                let theirs: Vec<_> = theirs.collect();
                let mut all = line.chain(&theirs);
                let is_known = all.any(|version| version.get(spot) == Some(value));
                if of_onto.get(spot) == Some(value) && !is_known {
                    counts[2] += 1;
                    assert_ne!(last.get(spot), Some(value), "{spot:?} is back in {context}");
                }
            }
        }
    }
    println!("{counts:?}");
    assert!(counts.iter().all(|n| n * ONE_IN > 20), "{counts:?}");
}

// ------------------------------------------------------------------ rules that ask

fn shop() -> Snapshot {
    let mut g = Graph::directed();
    g.add_nodes(["depot", "shop", "mall"]).unwrap();
    g.add_edges([("depot", "shop", 5), ("shop", "mall", 2)])
        .unwrap();
    g.set_node_attr("shop", "price", 10).unwrap();
    g.set_node_attr("shop", "name", "Corner").unwrap();
    g.commit("base")
}

fn version(on: &Snapshot, edit: impl FnOnce(&mut Graph) -> Result<()>) -> Snapshot {
    let mut g = on.branch();
    edit(&mut g).unwrap();
    g.commit("edited")
}

#[test]
fn a_function_decides_about_each_conflict() {
    let base = shop();
    let a = version(&base, |g| {
        g.set_weight("depot", "shop", 7)?;
        g.set_node_attr("shop", "price", 12)?;
        g.set_node_attr("shop", "name", "Corner Shop")
    });
    let b = version(&base, |g| {
        g.set_weight("depot", "shop", 4)?;
        g.set_node_attr("shop", "price", 9)?;
        g.set_node_attr("shop", "name", "The Corner")
    });
    let mut asked = Vec::new();
    let options = MergeOptions::new().with_resolver(|conflict| {
        asked.push(conflict.clone());
        Ok(match conflict {
            Conflict::Edge { ours, theirs, .. } => Resolution::Weight(*ours.max(theirs)),
            Conflict::Attribute { key, .. } if key == "price" => {
                Resolution::Value(Some(Value::Int(11)))
            }
            _ => Resolution::Theirs,
        })
    });
    let made = merge_with(&a, &b, "", None, options).unwrap();
    assert_eq!(made.weight("depot", "shop").unwrap(), 7);
    let shop = made.node_attrs("shop").unwrap();
    assert_eq!(shop["price"], Value::Int(11));
    assert_eq!(shop["name"], Value::from("The Corner"));
    assert_eq!(asked, conflicts(merge(&a, &b, "").unwrap_err()));

    // A value of its own is a change of the merge, which the other side gets.
    let back = merge(&b, &made, "").unwrap();
    assert_eq!(back.node_attrs("shop").unwrap()["price"], Value::Int(11));

    // An edge and an attribute can go, too.
    let options = MergeOptions::new().with_resolver(|conflict| {
        Ok(match conflict {
            Conflict::Edge { .. } => Resolution::Weight(None),
            _ => Resolution::Value(None),
        })
    });
    let made = merge_with(&a, &b, "", None, options).unwrap();
    assert!(!made.has_edge("depot", "shop") && made.node_attrs("shop").unwrap().is_empty());
}

#[test]
fn what_a_function_leaves_open_fails_the_merge() {
    let base = shop();
    let a = version(&base, |g| {
        g.set_weight("depot", "shop", 7)?;
        g.set_node_attr("shop", "price", 12)
    });
    let b = version(&base, |g| {
        g.set_weight("depot", "shop", 4)?;
        g.set_node_attr("shop", "price", 9)
    });
    let weights_only = || {
        MergeOptions::new().with_resolver(|conflict| {
            Ok(match conflict {
                Conflict::Edge { .. } => Resolution::Ours,
                _ => Resolution::Unresolved,
            })
        })
    };
    let left = conflicts(merge_with(&a, &b, "", None, weights_only()).unwrap_err());
    let is_price = |c: &Conflict| matches!(c, Conflict::Attribute { key, .. } if key == "price");
    assert!(left.len() == 1 && is_price(&left[0]), "{left:?}");

    // The same in a workspace, which stays as it was, and an error of the function itself.
    let mut w = a.branch();
    let changes = diff(&base, &b).unwrap();
    let left = conflicts(w.apply_diff_with(&changes, weights_only()).unwrap_err());
    assert!(left.len() == 1 && is_price(&left[0]));
    let refuses = MergeOptions::new()
        .with_resolver(|_| Err(Error::InvalidArgument("the curator is on holiday".into())));
    let e = w.apply_diff_with(&changes, refuses).unwrap_err();
    assert!(matches!(e, Error::InvalidArgument(why) if why == "the curator is on holiday"));
    assert!(!w.has_uncommitted_edits());

    // What does not fit is an error, not a guess.
    for resolution in [
        Resolution::Weight(Some(1)),
        Resolution::Value(Some(Value::Int(1))),
    ] {
        let options = MergeOptions::new().with_resolution(resolution);
        let e = merge_with(&a, &b, "", None, options).unwrap_err();
        assert!(matches!(e, Error::InvalidArgument(_)), "{e:?}");
    }
    let null = MergeOptions::new().with_resolver(|conflict| {
        Ok(match conflict {
            Conflict::Edge { .. } => Resolution::Ours,
            _ => Resolution::Value(Some(Value::Null)),
        })
    });
    let e = merge_with(&a, &b, "", None, null).unwrap_err();
    assert!(matches!(e, Error::InvalidArgument(_)), "{e:?}");
}

/// One conflict of several about a node keeps it. The others hold for their own part.
#[test]
fn a_node_stays_if_one_of_its_conflicts_is_decided_like_that() {
    let base = shop();
    let a = version(&base, |g| {
        g.add_edge("mall", "shop", 1)?;
        g.set_node_attr("shop", "price", 12)?;
        g.set_node_attr("shop", "phone", 555)
    });
    let b = version(&base, |g| g.remove_node("shop"));
    let found = conflicts(merge(&a, &b, "").unwrap_err());
    assert_eq!(found.len(), 3, "{found:?}");

    let only = |keep: fn(&Conflict) -> bool| {
        let options = MergeOptions::new().with_resolver(move |conflict| {
            Ok(if keep(conflict) {
                Resolution::Ours
            } else {
                Resolution::Theirs
            })
        });
        content(&merge_with(&a, &b, "", None, options).unwrap())
    };
    let name = ("name".to_string(), Value::from("Corner"));
    let edges = |world: &World| -> Vec<String> {
        world
            .links
            .keys()
            .map(|(u, v, _)| format!("{u}>{v}"))
            .collect()
    };

    let gone = only(|_| false);
    assert!(!gone.nodes.contains_key("shop") && gone.links.is_empty());
    // The new edge keeps the node, with the edges that it had, but not what else is new.
    let linked = only(|c| matches!(c, Conflict::NodeInUse { .. }));
    assert_eq!(edges(&linked), ["depot>shop", "mall>shop", "shop>mall"]);
    assert_eq!(linked.nodes["shop"], Bag::from([name.clone()]));
    // The price keeps it, but the new edge goes, and the phone number.
    let priced = only(|c| matches!(c, Conflict::Attribute { .. }));
    assert_eq!(edges(&priced), ["depot>shop", "shop>mall"]);
    let price = ("price".to_string(), Value::Int(12));
    assert_eq!(priced.nodes["shop"], Bag::from([name, price]));
}

/// A change set tells only what changes. What comes back in a workspace has what the change set says about
/// it, and an edge whose weight nobody knows stays a conflict.
#[test]
fn a_change_set_brings_back_what_it_knows() {
    let base = version(&shop(), |g| g.set_edge_attr("depot", "shop", "lanes", 2));
    let gone = version(&base, |g| g.remove_node("shop"));
    let slower = version(&base, |g| g.set_weight("depot", "shop", 9));
    let wider = version(&base, |g| g.set_edge_attr("depot", "shop", "lanes", 4));

    let mut w = gone.branch();
    w.apply_diff_with(&diff(&base, &slower).unwrap(), theirs())
        .unwrap();
    let made = content(&w.commit(""));
    assert_eq!(made.nodes["shop"], Bag::new());
    let link = ("depot".to_string(), "shop".to_string(), String::new());
    assert_eq!(
        made.links,
        BTreeMap::from([(link.clone(), (9, Bag::new()))])
    );

    let mut w = gone.branch();
    let changes = diff(&base, &wider).unwrap();
    let found = conflicts(w.apply_diff_with(&changes, theirs()).unwrap_err());
    assert!(matches!(&found[..], [Conflict::Attribute { key, .. }] if key == "lanes"));

    // The functions that know the version bring everything back.
    let made = content(&merge_with(&gone, &wider, "", None, theirs()).unwrap());
    assert_eq!(made, content(&wider));
}

#[test]
fn every_function_takes_a_rule() {
    let base = shop();
    let a = version(&base, |g| g.set_weight("depot", "shop", 7));
    let b = version(&base, |g| g.set_weight("depot", "shop", 4));
    let weight = |s: &Snapshot| s.weight("depot", "shop").unwrap();

    let longer = version(&b, |g| g.set_weight("depot", "shop", 3));
    let e = rebase_with(&longer, &a, Nodes::Explicit).unwrap_err();
    assert!(matches!(e, Error::ReplayConflict { .. }), "{e:?}");
    assert_eq!(weight(&rebase_with(&longer, &a, ours()).unwrap()), 7);
    assert_eq!(weight(&rebase_with(&longer, &a, theirs()).unwrap()), 3);
    // The rule is asked about each commit of a replay.
    let mut asked = 0;
    let counting = MergeOptions::new().with_resolver(|_| {
        asked += 1;
        Ok(Resolution::Ours)
    });
    assert_eq!(weight(&rebase_with(&longer, &a, counting).unwrap()), 7);
    assert_eq!(asked, 2);

    let changes = diff(&base, &b).unwrap();
    let amended =
        |options| amend_with(&a, base.version_id(), &changes, "", options).map(|s| weight(&s));
    assert!(amended(MergeOptions::new()).is_err());
    assert_eq!((amended(ours()), amended(theirs())), (Ok(4), Ok(7)));

    let later = version(&a, |g| g.set_weight("depot", "shop", 8));
    let reverted = |options| revert_with(&later, a.version_id(), "", options).map(|s| weight(&s));
    assert!(reverted(MergeOptions::new()).is_err());
    assert_eq!((reverted(ours()), reverted(theirs())), (Ok(8), Ok(5)));

    // The second of two writers.
    for (options, expected) in [(ours(), 7), (theirs(), 4)] {
        let (_dir, repo) = Scratch::new();
        let start = repo.publish("main", &base, None).unwrap().commit_id();
        repo.publish("main", &a, Some(start)).unwrap();
        let e = repo.publish("main", &b, Some(start)).unwrap_err();
        assert!(matches!(e, Error::ReplayConflict { .. }), "{e:?}");
        let made = repo.publish_with("main", &b, Some(start), options).unwrap();
        assert_eq!(weight(&made), expected);
        let read = Repository::open(repo.path())
            .unwrap()
            .checkout("main")
            .unwrap();
        assert_eq!(
            (weight(&read), read.commit_id()),
            (expected, made.commit_id())
        );
    }
}

/// A merge that is made again on another base keeps what was decided about it.
#[test]
fn a_rebase_keeps_the_decisions_of_a_merge() {
    let base = shop();
    let a = version(&base, |g| g.set_weight("depot", "shop", 7));
    let b = version(&base, |g| {
        g.set_weight("depot", "shop", 4)?;
        g.add_node("kiosk")
    });
    let settled = merge_with(&a, &b, "settled", None, ours()).unwrap();
    let elsewhere = version(&base, |g| g.add_node("harbor"));
    let moved = rebase_with(&settled, &elsewhere, Nodes::Explicit).unwrap();
    assert_eq!(moved.weight("depot", "shop").unwrap(), 7);
    assert!(moved.has_node("kiosk") && moved.has_node("harbor"));
    assert_eq!(merge_bases(&moved, &b).unwrap(), [b.version_id()]);
}

/// Where the merge has changed nothing itself, there is nothing to replay: a node that came with it and
/// was taken back does not return.
#[test]
fn a_settled_merge_does_not_bring_back_what_was_taken_back() {
    let base = shop();
    let a = version(&base, |g| g.set_weight("depot", "shop", 7));
    let b = version(&base, |g| {
        g.set_weight("depot", "shop", 4)?;
        g.add_node("kiosk")
    });
    let settled = merge_with(&a, &b, "settled", None, ours()).unwrap();
    let undone = revert_with(&b, b.version_id(), "", Nodes::Explicit).unwrap();
    let moved = rebase_with(&settled, &undone, Nodes::Explicit).unwrap();
    assert_eq!(content(&moved), content(&a));

    let (_dir, repo) = Scratch::new();
    repo.publish("main", &undone, None).unwrap();
    let made = repo
        .publish("main", &settled, Some(base.commit_id()))
        .unwrap();
    assert_eq!(content(&made), content(&a));

    // A value of its own is a change of the merge, which stays.
    let longer = MergeOptions::new().with_resolver(|_| Ok(Resolution::Weight(Some(11))));
    let settled = merge_with(&a, &b, "settled", None, longer).unwrap();
    let moved = rebase_with(&settled, &undone, Nodes::Explicit).unwrap();
    assert_eq!(moved.weight("depot", "shop").unwrap(), 11);
    assert!(!moved.has_node("kiosk"));
    // Somebody else has changed it as well: that is for the caller to decide.
    let other = version(&undone, |g| g.set_weight("depot", "shop", 5));
    let other = version(&other, |g| g.set_weight("depot", "shop", 7));
    assert_eq!(
        content(&rebase_with(&a, &other, Nodes::Explicit).unwrap()),
        content(&a)
    );
    let other = version(&other, |g| g.set_weight("depot", "shop", 6));
    let e = rebase_with(&settled, &other, ours()).unwrap();
    assert_eq!(e.weight("depot", "shop").unwrap(), 6);
    let e = rebase_with(&settled, &other, Nodes::Explicit).unwrap_err();
    assert_eq!(conflicts(e).len(), 1);
}

/// A merge decides after all commits of its line. If one of them takes an edge and the next one brings it
/// again, neither is in conflict with somebody else who takes it. The decision of the merge still holds.
#[test]
fn a_settled_merge_decides_after_the_commits_before_it() {
    let base = shop();
    let gone = version(&base, |g| g.remove_edge("depot", "shop"));
    let again = version(&gone, |g| g.add_edge("depot", "shop", 9));
    let other = version(&base, |g| g.remove_edge("depot", "shop"));
    let other = version(&other, |g| g.set_edge_attr("shop", "mall", "lanes", 2));
    for (options, weight) in [(theirs(), None), (ours(), Some(9))] {
        let settled = merge_with(&again, &other, "", None, options).unwrap();
        assert_eq!(settled.weight("depot", "shop").ok(), weight);
        let moved = rebase_with(&settled, &other, Nodes::Explicit).unwrap();
        assert_eq!(content(&moved), content(&settled));
        // It does not hold against somebody who has brought the edge back since.
        let back = version(&other, |g| g.add_edge("depot", "shop", 6));
        let moved = rebase_with(&settled, &back, ours()).unwrap();
        assert_eq!(moved.weight("depot", "shop"), Ok(6));
    }
}

/// A decision is about what the two sides had. With another value on one of them, it is a new conflict.
#[test]
fn a_rebase_asks_about_a_conflict_that_has_changed() {
    let base = shop();
    let a = version(&base, |g| g.set_weight("depot", "shop", 7));
    let b = version(&base, |g| g.set_weight("depot", "shop", 4));
    let later = version(&b, |g| g.set_weight("depot", "shop", 3));
    let weight = |s: Snapshot| s.weight("depot", "shop").unwrap();
    for (options, decided) in [(ours(), 7), (theirs(), 4)] {
        let settled = merge_with(&a, &b, "", None, options).unwrap();
        let again = rebase_with(&settled, &b, Nodes::Explicit).unwrap();
        assert_eq!(weight(again), decided);
        let e = rebase_with(&settled, &later, Nodes::Explicit).unwrap_err();
        let found = conflicts(e);
        assert!(
            matches!(
                found[..],
                [Conflict::Edge {
                    ours: Some(3),
                    theirs: Some(7),
                    ..
                }]
            ),
            "{found:?}"
        );
        assert_eq!(weight(rebase_with(&settled, &later, ours()).unwrap()), 3);
        assert_eq!(weight(rebase_with(&settled, &later, theirs()).unwrap()), 7);
    }
}

/// A merge that came out as it is only with implied nodes keeps that rule, whatever else was settled.
#[test]
fn a_settled_merge_keeps_its_rule_for_nodes() {
    let mut g = Graph::directed();
    g.add_nodes(["x", "a", "b", "z"]).unwrap();
    g.add_edges([("x", "a", 1), ("x", "b", 1), ("z", "z", 1)])
        .unwrap();
    let base = g.commit("base");
    let a = version(&base, |g| {
        g.remove_node("a")?;
        g.set_weight("z", "z", 2)
    });
    let b = version(&base, |g| {
        g.remove_node("b")?;
        g.set_weight("z", "z", 3)
    });
    let linked = version(&base, |g| g.add_edge("x", "z", 1));
    let settled = merge_with(&a, &b, "", None, ours().with_nodes(Nodes::Implied)).unwrap();
    assert_eq!(settled.nodes(), ["z".into()]);
    let edges = [("x".into(), "z".into(), 1), ("z".into(), "z".into(), 2)];
    for options in [MergeOptions::new(), ours(), theirs(), Nodes::Implied.into()] {
        assert_eq!(
            rebase_with(&settled, &linked, options).unwrap().edges(),
            edges
        );
    }
}

/// What a rebase has made of a merge is made again like the merge itself, also if there is no conflict left in
/// it: nothing comes back, and nothing is forgotten.
#[test]
fn a_merge_that_a_rebase_has_made_is_made_again() {
    let base = shop();
    let a = version(&base, |g| g.set_weight("depot", "shop", 7));
    let b = version(&base, |g| g.set_weight("depot", "shop", 4));
    let end = version(&b, |g| g.add_node("kiosk"));
    let undone = revert_with(&end, end.version_id(), "", Nodes::Explicit).unwrap();
    let longer = || MergeOptions::new().with_resolver(|_| Ok(Resolution::Weight(Some(11))));
    for (options, weight) in [(ours(), 7), (theirs(), 4), (longer(), 11)] {
        let settled = merge_with(&a, &end, "", None, options).unwrap();
        let on_b = rebase_with(&settled, &b, Nodes::Explicit).unwrap();
        assert_eq!(content(&on_b), content(&settled));
        for merge in [&settled, &on_b] {
            let moved = rebase_with(merge, &undone, Nodes::Explicit).unwrap();
            assert_eq!(moved.weight("depot", "shop"), Ok(weight));
            assert!(!moved.has_node("kiosk"));
        }
        let (_dir, repo) = Scratch::new();
        repo.publish("main", &undone, None).unwrap();
        let made = repo.publish("main", &on_b, Some(b.commit_id())).unwrap();
        assert!(!made.has_node("kiosk"));
    }
}

/// What the caller says about a new conflict counts, whatever the merge has said about another one, and one
/// question is enough.
#[test]
fn an_answer_counts_more_than_an_older_decision() {
    let base = shop();
    let a = version(&base, |g| g.set_weight("depot", "shop", 7));
    let b = version(&base, |g| g.set_weight("depot", "shop", 4));
    let without = MergeOptions::new().with_resolver(|_| Ok(Resolution::Weight(None)));
    let settled = merge_with(&a, &b, "", None, without).unwrap();
    assert!(!settled.has_edge("depot", "shop"));
    let slower = version(&a, |g| g.set_weight("depot", "shop", 6));
    let changes = diff(&a, &slower).unwrap();
    for amends in [false, true] {
        let mut asked = Vec::new();
        let options = MergeOptions::new().with_resolver(|conflict| {
            asked.push(conflict.clone());
            Ok(Resolution::Weight(Some(4)))
        });
        let moved = match amends {
            false => rebase_with(&settled, &slower, options),
            true => amend_with(&settled, a.version_id(), &changes, "", options),
        };
        assert_eq!(moved.unwrap().weight("depot", "shop"), Ok(4));
        let sides = |c: &Conflict| match c {
            Conflict::Edge { ours, theirs, .. } => (*ours, *theirs),
            other => panic!("{other}"),
        };
        let asked: Vec<_> = asked.iter().map(sides).collect();
        assert_eq!(asked, [(Some(6), Some(4))]);
    }

    // The question about a node is a new one with every new edge there, and the answer is about all of them.
    let closed = version(&base, |g| g.remove_node("shop"));
    let linked = version(&base, |g| g.add_edge("mall", "shop", 1));
    let settled = merge_with(&closed, &linked, "", None, theirs()).unwrap();
    assert_eq!(content(&settled), content(&linked));
    assert_eq!(
        content(&rebase_with(&settled, &linked, Nodes::Explicit).unwrap()),
        content(&linked)
    );
    let more = version(&linked, |g| g.add_edge("shop", "depot", 3));
    let found = conflicts(rebase_with(&settled, &more, Nodes::Explicit).unwrap_err());
    assert!(matches!(&found[..], [Conflict::NodeInUse { edges, .. }] if edges.len() == 2));
    let moved = rebase_with(&settled, &more, ours()).unwrap();
    assert_eq!(content(&moved), content(&more));
    let moved = rebase_with(&settled, &more, theirs()).unwrap();
    assert!(!moved.has_node("shop"));
}

/// A decision about whether something is there holds although the commits before the merge meet no conflict on
/// the new base, or each end of an edge is decided in another way.
#[test]
fn a_decision_about_a_node_needs_no_conflict() {
    let mut g = Graph::directed();
    g.add_nodes(["a", "b"]).unwrap();
    let base = g.commit("base");
    let link = |on: &Snapshot| version(on, |g| g.add_edge("a", "b", 1));
    let gone = version(&link(&base), |g| g.remove_node("a"));
    let linked = link(&base);
    for (one, other) in [(&gone, &linked), (&linked, &gone)] {
        for rule in [ours, theirs] {
            let settled = merge_with(one, other, "", None, rule()).unwrap();
            let moved = rebase_with(&settled, other, Nodes::Explicit).unwrap();
            assert_eq!(content(&moved), content(&settled));
        }
    }

    let gone = version(&base, |g| g.remove_nodes(["a", "b"]));
    let new = version(&base, |g| g.add_node("z"));
    let both = version(&new, |g| g.add_edges([("a", "b", 1), ("b", "a", 1)]));
    let first_ends = MergeOptions::new().with_resolver(|conflict| match conflict {
        Conflict::MissingEndpoint { u, node, .. } if u == node => Ok(Resolution::Theirs),
        _ => Ok(Resolution::Ours),
    });
    let settled = merge_with(&gone, &both, "", None, first_ends).unwrap();
    assert_eq!(settled.nodes(), ["a".into(), "b".into(), "z".into()]);
    assert_eq!(settled.edge_count(), 0);
    let undone = revert_with(&both, new.version_id(), "", Nodes::Explicit).unwrap();
    let moved = rebase_with(&settled, &undone, Nodes::Explicit).unwrap();
    assert_eq!(moved.nodes(), ["a".into(), "b".into()]);
    assert_eq!(moved.edge_count(), 0);
    // Without the edges, nothing speaks for the nodes.
    let undone = revert_with(&undone, both.version_id(), "", Nodes::Explicit).unwrap();
    let moved = rebase_with(&settled, &undone, Nodes::Explicit).unwrap();
    assert_eq!(moved.node_count(), 0);
}

/// A value that the merge itself has given to something that one side had removed keeps it, as long as the other
/// side has it.
#[test]
fn a_value_of_the_merge_itself_keeps_what_it_is_for() {
    let base = shop();
    let closed = version(&base, |g| g.remove_edge("depot", "shop"));
    let slower = version(&base, |g| {
        g.set_weight("depot", "shop", 9)?;
        g.set_edge_attr("depot", "shop", "lanes", 1)
    });
    let limited = MergeOptions::new().with_resolver(|conflict| {
        Ok(match conflict {
            Conflict::Edge { .. } => Resolution::Weight(Some(11)),
            _ => Resolution::Theirs,
        })
    });
    let settled = merge_with(&closed, &slower, "", None, limited).unwrap();
    let road = |s: &Snapshot| {
        let link = ("depot".to_string(), "shop".to_string(), String::new());
        content(s).links.get(&link).cloned()
    };
    let lanes = Bag::from([("lanes".to_string(), Value::Int(1))]);
    assert_eq!(road(&settled), Some((11, lanes)));

    // The others have the road as it was before. Then it is there, but the 11 was for another one.
    let undone = revert_with(&slower, slower.version_id(), "", Nodes::Explicit).unwrap();
    let found = conflicts(rebase_with(&settled, &undone, Nodes::Explicit).unwrap_err());
    let expected = Conflict::Edge {
        u: "depot".into(),
        v: "shop".into(),
        base: Some(9),
        ours: Some(5),
        theirs: Some(11),
    };
    assert_eq!(found, [expected]);
    for (rule, weight) in [(ours(), 5), (theirs(), 11)] {
        let moved = rebase_with(&settled, &undone, rule).unwrap();
        assert_eq!(road(&moved), Some((weight, Bag::new())));
    }
    // Lamps are new. Whoever keeps the road for them has the 11 as well.
    let lit = version(&slower, |g| g.set_edge_attr("depot", "shop", "lamps", 4));
    let found = conflicts(rebase_with(&settled, &lit, Nodes::Explicit).unwrap_err());
    assert!(
        matches!(
            &found[..],
            [Conflict::Edge {
                ours: Some(9),
                theirs: None,
                ..
            }]
        ),
        "{found:?}"
    );
    let both = [("lamps", 4), ("lanes", 1)].map(|(key, n)| (key.to_string(), Value::Int(n)));
    let moved = rebase_with(&settled, &lit, ours()).unwrap();
    assert_eq!(road(&moved), Some((11, Bag::from(both))));
    let moved = rebase_with(&settled, &lit, theirs()).unwrap();
    assert_eq!(road(&moved), None);
    // Without a value of its own, the merge has nothing against the removal any more.
    let settled_for_them = merge_with(&closed, &slower, "", None, theirs()).unwrap();
    let moved = rebase_with(&settled_for_them, &undone, Nodes::Explicit).unwrap();
    assert_eq!(content(&moved), content(&closed));
    // Now they have closed it, too.
    let gone = version(&undone, |g| g.remove_edge("depot", "shop"));
    let found = conflicts(rebase_with(&settled, &gone, Nodes::Explicit).unwrap_err());
    let expected = Conflict::Edge {
        u: "depot".into(),
        v: "shop".into(),
        base: Some(9),
        ours: None,
        theirs: Some(11),
    };
    assert_eq!(found, [expected]);

    // Whoever decides for a value of the merge has the road back as the merge had it.
    let base = version(&base, |g| g.set_edge_attr("depot", "shop", "lanes", 2));
    let closed = version(&base, |g| g.remove_edge("depot", "shop"));
    let wider = version(&base, |g| g.set_edge_attr("depot", "shop", "lanes", 3));
    let four = MergeOptions::new().with_resolution(Resolution::Value(Some(Value::Int(4))));
    let settled = merge_with(&closed, &wider, "", None, four).unwrap();
    let lanes = Bag::from([("lanes".to_string(), Value::Int(4))]);
    assert_eq!(road(&settled), Some((5, lanes.clone())));
    let gone = version(&wider, |g| g.remove_edge("depot", "shop"));
    let moved = rebase_with(&settled, &gone, ours()).unwrap();
    assert_eq!(road(&moved), None);
    let moved = rebase_with(&settled, &gone, theirs()).unwrap();
    assert_eq!(road(&moved), Some((5, lanes)));
}

/// What others have made of something that has such a value is a question of its own, also where the caller has
/// kept the thing itself. If the caller has decided that it goes, there is nothing left to ask.
#[test]
fn an_answer_about_a_node_does_not_drop_a_value_of_the_merge() {
    let base = shop();
    let closed = version(&base, |g| g.remove_node("shop"));
    let dearer = version(&base, |g| g.set_node_attr("shop", "price", 12));
    let eleven = MergeOptions::new().with_resolution(Resolution::Value(Some(Value::Int(11))));
    let settled = merge_with(&closed, &dearer, "", None, eleven).unwrap();
    let price = |s: &Snapshot| {
        content(s)
            .nodes
            .get("shop")
            .map(|shop| shop["price"].clone())
    };
    assert_eq!(price(&settled), Some(Value::Int(11)));
    let asks = |ours, theirs| Conflict::Attribute {
        u: "shop".into(),
        v: None,
        key: "price".into(),
        base: Some(Value::Int(if ours == 13 { 12 } else { 10 })),
        ours: Some(Value::Int(ours)),
        theirs,
    };

    let sold_out = version(&dearer, |g| g.set_node_attr("shop", "price", 13));
    for (stays, ends) in [(true, 11), (true, 13), (false, 0)] {
        let mut asked = Vec::new();
        let rule = MergeOptions::new().with_resolver(|conflict| {
            asked.push(conflict.clone());
            let is_removal = matches!(conflict, Conflict::Attribute { theirs: None, .. });
            Ok(match is_removal {
                true if stays => Resolution::Ours,
                false if ends == 13 => Resolution::Ours,
                _ => Resolution::Theirs,
            })
        });
        let moved = rebase_with(&settled, &sold_out, rule).unwrap();
        let removal = Conflict::Attribute {
            u: "shop".into(),
            v: None,
            key: "price".into(),
            base: Some(Value::Int(10)),
            ours: Some(Value::Int(13)),
            theirs: None,
        };
        if stays {
            assert_eq!(asked, [removal, asks(13, Some(Value::Int(11)))]);
            assert_eq!(price(&moved), Some(Value::Int(ends)));
        } else {
            assert_eq!(asked, [removal]);
            assert_eq!(price(&moved), None);
        }
    }
}

/// Whether a decision is found does not depend on the order in which a repository has made the nodes.
#[test]
fn decisions_do_not_depend_on_the_order_of_the_nodes() {
    for (first, second) in [("a", "z"), ("z", "a")] {
        for multi in [false, true] {
            let mut g = match multi {
                true => Graph::new_multi(false),
                false => Graph::undirected(),
            };
            g.add_nodes([first, second]).unwrap();
            let link = |g: &mut Graph, n: i64| match multi {
                true => g
                    .add_parallel_edge(
                        "z",
                        "a",
                        Some("k"),
                        1,
                        Attrs::from([("p".into(), Value::Int(n))]),
                    )
                    .map(drop),
                false => g.set_edge_attr("a", "z", "p", n),
            };
            if !multi {
                g.add_edge("z", "a", 1).unwrap();
            }
            link(&mut g, 1).unwrap();
            let base = g.commit("base");
            let edited = |n: i64| {
                version(&base, |g| {
                    if multi {
                        g.remove_parallel_edge("a", "z", "k")?;
                    }
                    link(g, n)
                })
            };
            let (mine, others) = (edited(2), edited(3));
            let settled = merge_with(&mine, &others, "", None, ours()).unwrap();
            let (_dir, repo) = Scratch::new();
            let more = version(&others, |g| g.add_node("kiosk"));
            let start = repo.publish("main", &base, None).unwrap().commit_id();
            repo.publish("main", &more, Some(start)).unwrap();
            let again = Repository::open(repo.path()).unwrap();
            again.checkout("main").unwrap();
            let published = again
                .publish_with("main", &settled, Some(start), Nodes::Explicit)
                .unwrap();
            let mut expected = content(&settled);
            expected.nodes.insert("kiosk".into(), Bag::new());
            assert_eq!(content(&published), expected, "{first} {second} {multi}");
        }
    }
}

/// A node that comes back with a merge has everything that the other side has of it by now, except for what the
/// caller has decided against.
#[test]
fn a_node_comes_back_as_the_other_side_has_it_now() {
    let base = shop();
    let closed = version(&base, |g| g.remove_node("shop"));
    let linked = version(&base, |g| {
        g.add_edge("mall", "shop", 1)?;
        g.set_node_attr("shop", "price", 12)
    });
    let settled = merge_with(&closed, &linked, "", None, theirs()).unwrap();
    assert_eq!(content(&settled), content(&linked));
    // The price is what it was at the beginning, so that nobody is asked about it.
    let cheaper = version(&linked, |g| g.set_node_attr("shop", "price", 10));
    let moved = rebase_with(&settled, &cheaper, Nodes::Explicit).unwrap();
    assert_eq!(content(&moved), content(&cheaper));
    // A phone number is new, but the new edge still speaks for the shop.
    let called = version(&linked, |g| g.set_node_attr("shop", "phone", 555));
    let found = conflicts(rebase_with(&settled, &called, Nodes::Explicit).unwrap_err());
    assert!(
        matches!(&found[..], [Conflict::AttributesInUse { .. }]),
        "{found:?}"
    );
    let moved = rebase_with(&settled, &called, ours()).unwrap();
    assert_eq!(content(&moved), content(&called));
    let moved = rebase_with(&settled, &called, theirs()).unwrap();
    assert_eq!(content(&moved), content(&linked));
}

fn price(n: i64) -> impl FnOnce(&mut Graph) -> Result<()> {
    move |g| g.set_node_attr("shop", "price", n)
}

fn price_of(s: &Snapshot) -> Option<Value> {
    s.node_attr("shop", "price").ok().flatten()
}

/// What a rule has been asked about: the values on both sides.
type Asked = Vec<(Option<Value>, Option<Value>)>;

fn asking<'r>(asked: &'r mut Asked, made: Resolution) -> MergeOptions<'r> {
    MergeOptions::new().with_resolver(move |conflict| {
        match conflict {
            Conflict::Attribute { ours, theirs, .. } => asked.push((ours.clone(), theirs.clone())),
            _ => asked.push((None, None)),
        }
        Ok(made.clone())
    })
}

/// A decision for the version that a merge is made on holds as well. Where the others have been at the same point
/// before they went on, nothing is in conflict any more, but both sides still have what they had.
#[test]
fn a_decision_for_the_first_side_holds_without_a_conflict() {
    let base = shop();
    let check = |mine: &dyn Fn(&mut Graph) -> Result<()>,
                 after: &dyn Fn(&mut Graph) -> Result<()>| {
        let a = version(&base, mine);
        let same = version(&base, mine);
        let theirs = version(&same, after);
        let settled = merge_with(&a, &theirs, "", None, ours()).unwrap();
        assert_eq!(content(&settled), content(&a));
        let moved = rebase_with(&settled, &same, Nodes::Explicit).unwrap();
        assert_eq!(content(&moved), content(&a));
        // Something that has nothing to do with it comes along, and what is new is still a question.
        let more = version(&theirs, |g| g.add_node("kiosk"));
        let settled = merge_with(&a, &more, "", None, ours()).unwrap();
        let moved = rebase_with(&settled, &same, Nodes::Explicit).unwrap();
        assert_eq!(content(&moved), content(&settled));
    };
    // A value and a weight.
    check(&|g| g.set_node_attr("shop", "price", 12), &|g| {
        g.set_node_attr("shop", "price", 13)
    });
    check(&|g| g.set_weight("depot", "shop", 7), &|g| {
        g.set_weight("depot", "shop", 9)
    });
    // A node and an edge that the first side needs, and the others have removed.
    check(
        &|g| {
            g.set_node_attr("shop", "phone", 555)?;
            g.add_edge("mall", "shop", 1)
        },
        &|g| g.remove_node("shop"),
    );
    check(&|g| g.set_edge_attr("depot", "shop", "lanes", 2), &|g| {
        g.remove_edge("depot", "shop")
    });
    // Those that it has removed, and that the others have made again.
    check(&|g| g.remove_node("shop"), &|g| {
        g.add_node("shop")?;
        g.set_node_attr("shop", "price", 12)?;
        g.add_edge("depot", "shop", 5)
    });
    check(&|g| g.remove_edge("depot", "shop"), &|g| {
        g.add_edge("depot", "shop", 6)?;
        g.set_edge_attr("depot", "shop", "lanes", 2)
    });
}

/// A merge before the last one goes on with what it has made, where a later one has decided about what the new base
/// has: it does not take the value that it has rejected itself.
#[test]
fn a_merge_goes_on_with_its_own_value_until_a_later_one_decides() {
    let base = shop();
    let [a, b, c] = [2, 3, 4].map(|n| version(&base, price(n)));
    for (first, value) in [(ours(), 2), (theirs(), 3)] {
        let first = merge_with(&a, &b, "", None, first).unwrap();
        assert_eq!(price_of(&first), Some(Value::Int(value)));
        for (second, value) in [(theirs(), 4), (ours(), value)] {
            let second = merge_with(&first, &c, "", None, second).unwrap();
            let onto = merge_with(&a, &c, "", None, theirs()).unwrap();
            let mut asked = Asked::new();
            let rule = asking(&mut asked, Resolution::Ours);
            let moved = rebase_with(&second, &onto, rule).unwrap();
            assert_eq!(
                (price_of(&moved), asked),
                (Some(Value::Int(value)), Vec::new())
            );
        }
    }
}

/// Whoever decides against a value of the new base has not decided about the one that the merge brings.
#[test]
fn an_answer_about_one_value_says_nothing_about_another_one() {
    let base = shop();
    let closed = version(&base, |g| g.remove_node("shop"));
    let [two, three] = [2, 3].map(|n| version(&base, price(n)));
    for (rule, value) in [
        (Resolution::Theirs, 3),
        (Resolution::Value(Some(Value::Int(9))), 9),
    ] {
        let rule = MergeOptions::new().with_resolution(rule);
        let settled = merge_with(&closed, &three, "", None, rule).unwrap();
        assert_eq!(price_of(&settled), Some(Value::Int(value)));
        let mut asked = Asked::new();
        let rule = asking(&mut asked, Resolution::Theirs);
        let moved = rebase_with(&settled, &two, rule).unwrap();
        assert_eq!(asked, [(Some(Value::Int(2)), None)]);
        assert_eq!(content(&moved), content(&settled));
    }
}

/// What the caller has just decided about the merge itself counts more than what it has decided before.
#[test]
fn an_answer_in_the_merge_itself_counts() {
    let base = shop();
    let closed = version(&base, |g| g.remove_node("shop"));
    let dearer = version(&base, price(3));
    let settled = merge_with(&closed, &dearer, "", None, theirs()).unwrap();
    // The shop is there again, without a price. That is another conflict than one with a shop that is gone.
    let news = version(&closed, |g| g.add_node("shop"));
    let news = diff(&closed, &news).unwrap();
    for (made, expected) in [
        (Resolution::Value(Some(Value::Int(9))), Some(9)),
        (Resolution::Ours, None),
        (Resolution::Theirs, Some(3)),
    ] {
        let mut asked = Asked::new();
        let rule = asking(&mut asked, made);
        let moved = amend_with(&settled, closed.version_id(), &news, "", rule).unwrap();
        assert_eq!(asked, [(None, Some(Value::Int(3)))]);
        assert_eq!(price_of(&moved), expected.map(Value::Int));
    }
}

/// A merge that has removed an edge removes it again if it is as it was. If somebody has made something of it, that is
/// a question.
#[test]
fn an_edge_that_a_merge_has_removed_goes_as_it_was() {
    let base = shop();
    let [slow, slower] = [7, 9].map(|w| version(&base, |g| g.set_weight("depot", "shop", w)));
    let none = MergeOptions::new().with_resolution(Resolution::Weight(None));
    let settled = merge_with(&slow, &slower, "", None, none).unwrap();
    assert!(!settled.has_edge("depot", "shop"));
    let kiosk = version(&slow, |g| g.add_node("kiosk"));
    let news = diff(&slow, &kiosk).unwrap();
    let moved = amend_with(&settled, slow.version_id(), &news, "", Nodes::Explicit).unwrap();
    assert!(!moved.has_edge("depot", "shop"));
    let wider = version(&slow, |g| g.set_edge_attr("depot", "shop", "lanes", 2));
    let news = diff(&slow, &wider).unwrap();
    let wider = |rule: MergeOptions<'_>| amend_with(&settled, slow.version_id(), &news, "", rule);
    let found = conflicts(wider(MergeOptions::new()).unwrap_err());
    let expected = Conflict::AttributesInUse {
        u: "depot".into(),
        v: Some("shop".into()),
        keys: vec!["lanes".into()],
    };
    assert_eq!(found, [expected]);
    let lanes = Bag::from([("lanes".to_string(), Value::Int(2))]);
    let road = ("depot".to_string(), "shop".to_string(), String::new());
    let moved = wider(ours()).unwrap();
    assert_eq!(content(&moved).links.get(&road), Some(&(7, lanes)));
    assert!(!wider(theirs()).unwrap().has_edge("depot", "shop"));
}

/// Parallel edges at a node that the caller has decided against do not come back with it, when something else
/// brings it back.
#[test]
fn refused_parallel_edges_stay_away() {
    for (u, v) in [("shop", "shop"), ("mall", "shop"), ("shop", "town")] {
        for directed in [false, true] {
            let mut g = Graph::new_multi(directed);
            for id in BTreeSet::from([u, v, "shop"]) {
                g.add_node(id).unwrap();
            }
            g.set_node_attr("shop", "price", 10).unwrap();
            g.add_parallel_edge(u, v, Some("old"), 1, Attrs::new())
                .unwrap();
            let base = g.commit("base");
            let closed = version(&base, |g| g.remove_node("shop"));
            let road = |key: &'static str| {
                move |g: &mut Graph| {
                    g.add_parallel_edge(u, v, Some(key), 1, Attrs::new())
                        .map(drop)
                }
            };
            let new = version(&version(&base, price(12)), road("new"));
            let settled = merge_with(&closed, &new, "", None, theirs()).unwrap();
            assert_eq!(content(&settled), content(&new));
            let newer = version(&new, road("newer"));
            let mut asked = 0;
            let rule = MergeOptions::new().with_resolver(|conflict| {
                assert!(matches!(conflict, Conflict::NodeInUse { .. }), "{conflict}");
                asked += 1;
                Ok(Resolution::Theirs)
            });
            let moved = rebase_with(&settled, &newer, rule).unwrap();
            // The price brings the shop back, with what it had before all this.
            let edges = moved.parallel_edges().unwrap();
            let keys: Vec<&str> = edges.iter().map(|e| &*e.key).collect();
            assert_eq!((asked, keys), (1, vec!["old"]));
            assert_eq!(price_of(&moved), Some(Value::Int(12)));
        }
    }
}

/// A node that a merge has removed goes again if all that it has now is what the merged version has removed, too.
#[test]
fn a_node_goes_again_with_what_it_had_before() {
    let base = version(&shop(), |g| g.set_edge_attr("depot", "shop", "lanes", 2));
    let slower = version(&base, |g| {
        g.set_weight("shop", "mall", 3)?;
        g.set_weight("depot", "shop", 6)?;
        g.set_edge_attr("depot", "shop", "lanes", 1)?;
        g.set_node_attr("shop", "price", 11)
    });
    let closed = version(&base, |g| g.remove_node("shop"));
    let settled = merge_with(&slower, &closed, "", None, theirs()).unwrap();
    assert!(!settled.has_node("shop"));
    // One of the four changes stays, so that this is still a conflict, but no other one than before.
    let fixed = version(&base, |g| g.set_weight("shop", "mall", 3));
    let news = diff(&slower, &fixed).unwrap();
    let moved = amend_with(&settled, slower.version_id(), &news, "", Nodes::Explicit).unwrap();
    assert_eq!(content(&moved), content(&settled));
}

/// What the merge has left out stays out, also where the node or the edge is there for another reason.
#[test]
fn what_a_merge_has_left_out_stays_out() {
    let base = shop();
    let closed = version(&base, |g| {
        g.remove_node("shop")?;
        g.add_edge("depot", "mall", 3)
    });
    let linked = version(&base, |g| {
        g.add_edge("mall", "shop", 1)?;
        g.set_node_attr("shop", "phone", 555)?;
        g.set_node_attr("shop", "note", "new")
    });
    // The shop stays with its telephone, but without the note and without the new road.
    let phone = || {
        MergeOptions::new().with_resolver(|conflict| {
            Ok(match conflict {
                Conflict::MissingAttributeTarget { key, .. } if key == "phone" => {
                    Resolution::Theirs
                }
                _ => Resolution::Ours,
            })
        })
    };
    let settled = merge_with(&closed, &linked, "", None, phone()).unwrap();
    let mut expected = content(&settled);
    let shop = &expected.nodes["shop"];
    assert!(shop.contains_key("phone") && !shop.contains_key("note"));
    assert!(!settled.has_edge("mall", "shop") && settled.has_edge("shop", "mall"));

    // Others need the shop, too. Then nothing is in conflict with what the merge brings.
    let open = version(&base, |g| g.set_node_attr("shop", "hours", 8));
    let moved = rebase_with(&settled, &open, ours()).unwrap();
    let hours = ("hours".to_string(), Value::Int(8));
    expected.nodes.get_mut("shop").unwrap().extend([hours]);
    assert_eq!(content(&moved), expected);

    // The same for a road.
    let blocked = version(&base, |g| g.remove_edge("depot", "shop"));
    let built = version(&base, |g| {
        g.set_edge_attr("depot", "shop", "lanes", 2)?;
        g.set_edge_attr("depot", "shop", "toll", 1)
    });
    let lanes = MergeOptions::new().with_resolver(|conflict| {
        Ok(match conflict {
            Conflict::MissingAttributeTarget { key, .. } if key == "lanes" => Resolution::Theirs,
            _ => Resolution::Ours,
        })
    });
    let settled = merge_with(&blocked, &built, "", None, lanes).unwrap();
    let road = |s: &Snapshot| {
        let link = ("depot".to_string(), "shop".to_string(), String::new());
        content(s).links.get(&link).cloned()
    };
    let lanes = Bag::from([("lanes".to_string(), Value::Int(2))]);
    assert_eq!(road(&settled), Some((5, lanes.clone())));
    let slower = version(&base, |g| g.set_weight("depot", "shop", 9));
    let moved = rebase_with(&settled, &slower, ours()).unwrap();
    assert_eq!(road(&moved), Some((9, lanes)));

    // And for a road beside another one: the shop is back for its price, and is there now for its own sake.
    let road = |g: &mut Graph, key| {
        let added = g.add_parallel_edge("depot", "shop", Some(key), 1, Attrs::new());
        added.map(drop)
    };
    let mut g = Graph::new_multi(true);
    g.add_nodes(["depot", "shop"]).unwrap();
    g.set_node_attr("shop", "price", 10).unwrap();
    road(&mut g, "old").unwrap();
    let base = g.commit("base");
    let closed = version(&base, |g| g.remove_node("shop"));
    let built = version(&version(&base, price(12)), |g| road(g, "new"));
    let no_road = || {
        MergeOptions::new().with_resolver(|conflict| {
            Ok(match conflict {
                Conflict::MissingEndpoint { .. } => Resolution::Ours,
                _ => Resolution::Theirs,
            })
        })
    };
    let settled = merge_with(&closed, &built, "", None, no_road()).unwrap();
    let open = version(&closed, |g| g.add_node("shop"));
    let moved = rebase_with(&settled, &open, no_road()).unwrap();
    for merge in [settled, moved] {
        let edges = merge.parallel_edges().unwrap();
        let keys: Vec<&str> = edges.iter().map(|e| &*e.key).collect();
        assert_eq!(
            (keys, price_of(&merge)),
            (vec!["old"], Some(Value::Int(12)))
        );
    }
}

/// A rebase makes a merge again that does not follow from its two versions any more, because one of the commits
/// before it had been merged there, too. Then the merge itself has made what the two do not give. That holds for a
/// node that stands alone, and it is no sign that nodes follow from their edges.
#[test]
fn a_merge_keeps_what_its_two_versions_do_not_give_any_more() {
    let base = version(&shop(), |g| g.add_node("yard"));
    let closed = version(&base, |g| g.remove_node("mall"));
    let other = version(&closed, |g| {
        g.add_node("mall")?;
        g.remove_node("yard")?;
        g.remove_edge("depot", "shop")
    });
    let painted = version(&closed, |g| g.set_node_attr("shop", "paint", 1));
    let merged = merge(&painted, &other, "").unwrap();
    assert!(merged.has_node("mall") && merged.has_node("depot"));
    let news = version(&base, |g| g.add_node("kiosk"));
    let moved = rebase_with(&merged, &news, Nodes::Explicit).unwrap();
    let more = version(&news, |g| g.add_node("park"));
    let again = rebase_with(&moved, &more, Nodes::Explicit).unwrap();
    let nodes = ["depot", "kiosk", "mall", "park", "shop"].map(Arc::from);
    assert_eq!((again.nodes(), again.edge_count()), (nodes.into(), 0));
    // So a node that the other side has removed is still a question where somebody needs it.
    let needed = version(&news, |g| g.add_edge("yard", "kiosk", 1));
    let asked = conflicts(rebase_with(&moved, &needed, Nodes::Explicit).unwrap_err());
    assert!(matches!(&asked[..], [Conflict::NodeInUse { node, .. }] if node == "yard"));

    // A road that was closed, and is there again with the weight that it had. The new base has another one.
    let closed = version(&base, |g| g.remove_edge("depot", "shop"));
    let other = version(&closed, |g| g.add_node("park"));
    let open = version(&closed, |g| g.add_edge("depot", "shop", 5));
    let merged = merge(&open, &other, "").unwrap();
    let slower = version(&base, |g| g.set_weight("depot", "shop", 9));
    let moved = rebase_with(&merged, &slower, theirs()).unwrap();
    assert_eq!(content(&moved), content(&merged));
    let more = version(&slower, |g| g.add_node("kiosk"));
    let again = rebase_with(&moved, &more, Nodes::Explicit).unwrap();
    assert_eq!(again.weight("depot", "shop"), Ok(5));
}

/// A merge has taken a value away that the others had not any more. They have removed its node since, and made it
/// again: they still do not have the value.
#[test]
fn a_value_stays_away_whatever_has_become_of_its_node() {
    let base = shop();
    let free = version(&base, |g| g.remove_node_attr("shop", "price"));
    let dearer = version(&base, price(12));
    let settled = merge_with(&dearer, &free, "", None, theirs()).unwrap();
    assert_eq!(price_of(&settled), None);
    let closed = version(&free, |g| g.remove_node("shop"));
    let moved = rebase_with(&settled, &closed, theirs()).unwrap();
    assert!(moved.has_node("shop") && price_of(&moved).is_none());
    let open = version(&closed, |g| g.add_node("shop"));
    let again = rebase_with(&moved, &open, Nodes::Explicit).unwrap();
    assert!(again.has_node("shop") && price_of(&again).is_none());
}

/// Nodes have followed from their edges in a merge, and are entities of their own when it is made again. But its
/// rule tells what becomes of them: a node that stands alone on the new base stays.
#[test]
fn a_merge_is_made_again_by_its_own_rule() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    g.add_edges([("a", "b", 1)]).unwrap();
    let start = g.commit("start");
    let without = version(&start, |g| g.remove_node("a"));
    let named = version(&start, |g| g.set_node_attr("a", "k", 4));
    let both = |a: &Snapshot, b: &Snapshot| merge_with(a, b, "", None, Nodes::Implied).unwrap();
    let merged = both(&named, &without);
    assert!(merged.has_node("a") && !merged.has_node("b"));
    let onto = both(&without, &named);
    assert!(onto.has_node("a") && onto.has_node("b"));
    let moved = rebase_with(&merged, &onto, Nodes::Explicit).unwrap();
    assert_eq!(content(&moved), content(&onto));
}

/// The merge knows what has become of a conflict that a commit before it has: with an edge that the version merged
/// has as well. Nobody is asked about that.
#[test]
fn a_merge_by_another_rule_knows_the_conflicts_before_it() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b", "c", "d"]).unwrap();
    g.add_edges([("a", "d", 1)]).unwrap();
    let start = g.commit("start");
    let linked = version(&start, |g| g.add_edges([("a", "b", 3)]));
    let theirs = version(&linked, |g| g.add_edges([("c", "d", 1)]));
    let mine = version(&start, |g| {
        g.remove_node("a")?;
        g.add_edges([("b", "c", 1)])
    });
    let merged = merge_with(&mine, &theirs, "", None, Nodes::Implied).unwrap();
    let moved = rebase_with(&merged, &linked, Nodes::Explicit).unwrap();
    assert_eq!(content(&moved), content(&merged));
}

/// A merge has left something alone that was no question in it. On another base, a merge of its two versions takes
/// that away, because the version merged has undone what somebody else had done there. But both sides have what
/// they had.
#[test]
fn what_a_merge_has_left_alone_stays() {
    type Edit = fn(&mut Graph) -> Result<()>;
    let edits: [[Edit; 2]; 4] = [
        [
            |g| g.set_node_attr("mall", "floors", 3),
            |g| g.remove_node_attr("mall", "floors"),
        ],
        [
            |g| g.set_weight("depot", "shop", 9),
            |g| g.set_weight("depot", "shop", 5),
        ],
        [
            |g| g.add_edge("depot", "mall", 1),
            |g| g.remove_edge("depot", "mall"),
        ],
        [|g| g.add_node("pier"), |g| g.remove_node("pier")],
    ];
    for [edit, undo] in edits {
        let start = shop();
        let older = version(&start, edit);
        let knows = merge(&version(&start, price(11)), &older, "").unwrap();
        let undone = version(&knows, undo);
        let mine = version(&version(&start, price(12)), edit);
        let settled = merge_with(&mine, &undone, "", None, ours()).unwrap();
        assert_eq!(content(&settled), content(&mine));
        let onto = version(&older, |g| g.add_node("bank"));
        let moved = rebase_with(&settled, &onto, Nodes::Explicit).unwrap();
        let mut expected = content(&settled);
        expected.nodes.insert("bank".into(), Bag::new());
        assert_eq!(content(&moved), expected);
    }
}

/// An edge that the caller takes away does not stay for something about which the merge has decided before, and so
/// does a node that was there because of it.
#[test]
fn what_the_caller_takes_away_does_not_stay_for_an_older_decision() {
    let base = version(&shop(), |g| g.set_edge_attr("depot", "shop", "lanes", 1));
    let wide = version(&base, |g| g.set_edge_attr("depot", "shop", "lanes", 2));
    let slower = version(&base, |g| g.set_weight("depot", "shop", 9));
    let no_road = version(&base, |g| g.remove_edge("depot", "shop"));
    let no_shop = version(&base, |g| g.remove_node("shop"));
    for (closed, has_shop) in [(no_road, true), (no_shop, false)] {
        let settled = merge_with(&wide, &closed, "", None, ours()).unwrap();
        assert_eq!(content(&settled), content(&wide));
        let mut asked = Vec::new();
        let rule = MergeOptions::new().with_resolver(|conflict| {
            asked.push(conflict.clone());
            Ok(Resolution::Theirs)
        });
        let moved = rebase_with(&settled, &slower, rule).unwrap();
        assert!(
            matches!(
                asked[..],
                [Conflict::Edge {
                    ours: Some(9),
                    theirs: None,
                    ..
                }]
            ),
            "{asked:?}"
        );
        assert!(!moved.has_edge("depot", "shop"));
        assert_eq!(moved.has_node("shop"), has_shop);
    }
}

/// A change of the merge itself brings a node back that the new base has removed, if the caller says so. It comes
/// with what it had in the merge, but not with an edge that the caller has decided against.
#[test]
fn what_the_caller_has_refused_does_not_come_with_something_else() {
    let base = shop();
    let slow = version(&base, |g| g.set_weight("depot", "shop", 9));
    let other = version(&base, |g| {
        g.remove_edge("depot", "shop")?;
        g.set_weight("shop", "mall", 3)
    });
    let rule = MergeOptions::new().with_resolution(Resolution::Weight(Some(6)));
    let settled = merge_with(&slow, &other, "", None, rule).unwrap();
    assert_eq!(settled.weight("depot", "shop"), Ok(6));
    let closed = version(&slow, |g| g.remove_node("shop"));
    let rule = MergeOptions::new().with_resolver(|conflict| {
        Ok(match conflict {
            Conflict::Edge { u, .. } if u == "shop" => Resolution::Weight(None),
            _ => Resolution::Theirs,
        })
    });
    let moved = rebase_with(&settled, &closed, rule).unwrap();
    assert_eq!(moved.weight("depot", "shop"), Ok(6));
    assert_eq!(price_of(&moved), Some(Value::Int(10)));
    assert!(!moved.has_edge("shop", "mall"));
}

/// A shop that a merge has kept has lost a road and its price since, because the new base has taken them away. If
/// the caller has to be asked about the shop once more, the answer does not bring them back from the merged version.
#[test]
fn what_a_node_has_lost_does_not_come_back_with_an_answer() {
    for kind in kinds().filter(|kind| kind.nodes == Nodes::Explicit) {
        let key = if kind.multi { "x" } else { "" };
        let road = |from: &str| (from.to_string(), "shop".to_string(), key.to_string());
        let without = |world: &World, id: &str| {
            let mut out = world.clone();
            out.nodes.remove(id);
            out.links.retain(|(u, v, _), _| u != id && v != id);
            out
        };
        let mut all = World::default();
        for id in ["bank", "depot", "mall"] {
            all.nodes.insert(id.into(), Bag::new());
        }
        let of_shop = [("name", "Corner".into()), ("price", Value::Int(10))];
        let of_shop = of_shop.map(|(key, value)| (key.to_string(), value));
        all.nodes.insert("shop".into(), Bag::from(of_shop));
        all.links = BTreeMap::from(["depot", "mall"].map(|from| (road(from), (1, Bag::new()))));
        let base = commit(&empty(kind), &all);

        let closed = commit(&base, &without(&all, "shop"));
        let mut linked = all.clone();
        linked.links.insert(road("bank"), (1, Bag::new()));
        let linked = commit(&base, &linked);
        let merged = merge_with(&closed, &linked, "", None, theirs()).unwrap();
        assert_eq!(content(&merged), content(&linked));

        let mut less = all.clone();
        less.links.remove(&road("depot"));
        less.nodes.get_mut("shop").unwrap().remove("price");
        let first = commit(&base, &less);
        let mut expected = less.clone();
        expected.links.insert(road("bank"), (1, Bag::new()));
        let moved = rebase_with(&merged, &first, kind.nodes).unwrap();
        assert_eq!(content(&moved), expected, "{kind:?}");

        // Without the bank, the new road is in question, and the shop with it.
        let second = commit(&first, &without(&less, "bank"));
        let mut asked = Vec::new();
        let rule = MergeOptions::new().with_resolver(|conflict| {
            asked.push(conflict.clone());
            Ok(Resolution::Theirs)
        });
        let moved = rebase_with(&moved, &second, rule).unwrap();
        let about_shop =
            |c: &Conflict| matches!(c, Conflict::MissingEndpoint { node, .. } if node == "shop");
        assert!(asked.iter().any(about_shop), "{kind:?}: {asked:?}");
        assert_eq!(content(&moved), expected, "{kind:?}");
    }
}

/// A merge has left a road out that one side had closed and the other one had rebuilt. On a base without one of its
/// ends, the road is in question once more. What the caller says about it now is what comes out.
#[test]
fn an_answer_about_an_edge_stands_where_its_end_comes_back_with_it() {
    let version = |on: &Snapshot, edit: &dyn Fn(&mut Graph)| {
        let mut g = on.branch();
        edit(&mut g);
        g.commit("")
    };
    let base = version(&Graph::undirected().commit(""), &|g| {
        g.add_nodes(["depot", "mall", "shop"]).unwrap();
        g.add_edges([("depot", "shop", 1), ("depot", "mall", 2)])
            .unwrap();
        g.set_node_attr("depot", "name", "North").unwrap();
    });
    let closed = version(&base, &|g| g.remove_edge("depot", "shop").unwrap());
    let rebuilt = version(&base, &|g| g.set_weight("depot", "shop", 5).unwrap());
    let merged = merge_with(&closed, &rebuilt, "", None, ours()).unwrap();
    assert!(!merged.has_edge("depot", "shop"));
    let without = version(&base, &|g| g.remove_node("depot").unwrap());
    for (answer, weight) in [
        (Resolution::Weight(Some(9)), Some(9)),
        (Resolution::Theirs, Some(5)),
        (Resolution::Ours, None),
    ] {
        let mut asked = Vec::new();
        let rule = MergeOptions::new().with_resolver(|conflict| {
            asked.push(conflict.clone());
            Ok(answer.clone())
        });
        let moved = rebase_with(&merged, &without, rule).unwrap();
        assert!(
            matches!(
                &asked[..],
                [Conflict::Edge {
                    theirs: Some(5),
                    ..
                }]
            ),
            "{asked:?}"
        );
        assert_eq!(moved.weight("depot", "shop").ok(), weight, "{answer:?}");
        assert_eq!(moved.has_node("depot"), weight.is_some(), "{answer:?}");
    }
}

/// Something that the merge has brought back from the merged version is in question if the others have something
/// else there by now, also where it was in no conflict itself.
#[test]
fn what_a_merge_has_brought_back_is_in_question_with_another_value() {
    let base = shop();
    let quiet = version(&base, |g| g.remove_edge("shop", "mall"));
    let closed = version(&quiet, |g| g.remove_node("shop"));
    let slower = version(&base, |g| g.set_weight("depot", "shop", 9));
    let settled = merge_with(&closed, &slower, "", None, theirs()).unwrap();
    assert_eq!(content(&settled), content(&slower));
    let open = version(&closed, |g| g.add_node("shop"));
    let moved = rebase_with(&settled, &open, theirs()).unwrap();
    assert_eq!(moved.weight("shop", "mall"), Ok(2));
    let other = version(&open, |g| g.add_edge("shop", "mall", 7));
    let found = conflicts(rebase_with(&moved, &other, Nodes::Explicit).unwrap_err());
    assert!(
        matches!(
            found[..],
            [Conflict::Edge {
                ours: Some(7),
                theirs: Some(2),
                ..
            }]
        ),
        "{found:?}"
    );
}

/// Another parallel edge, another weight or another value where the merge has decided about a node or an edge is
/// a new question.
#[test]
fn another_use_of_a_node_is_another_conflict() {
    let mut g = Graph::new_multi(true);
    g.add_nodes(["a", "b"]).unwrap();
    let base = g.commit("base");
    let link = |on: &Snapshot, key: &str| {
        version(on, |g| {
            let key = g.add_parallel_edge("a", "b", Some(key), 1, Attrs::new());
            key.map(drop)
        })
    };
    let (used, gone) = (link(&base, "old"), version(&base, |g| g.remove_node("a")));
    let settled = merge_with(&used, &gone, "", None, theirs()).unwrap();
    assert!(!settled.has_node("a"));
    let moved = version(&used, |g| g.remove_parallel_edge("a", "b", "old"));
    let moved = link(&moved, "new");
    let e = rebase_with(&settled, &moved, Nodes::Explicit).unwrap_err();
    assert!(matches!(conflicts(e)[..], [Conflict::NodeInUse { .. }]));
    let kept = rebase_with(&settled, &moved, ours()).unwrap();
    assert_eq!(content(&kept), content(&moved));

    let base = shop();
    let used = version(&base, |g| g.set_node_attr("shop", "phone", 555));
    let gone = version(&base, |g| g.remove_node("shop"));
    let settled = merge_with(&used, &gone, "", None, theirs()).unwrap();
    let same = version(&used, |g| g.add_node("kiosk"));
    let moved = rebase_with(&settled, &same, Nodes::Explicit).unwrap();
    assert!(!moved.has_node("shop") && moved.has_node("kiosk"));
    let other = version(&used, |g| g.set_node_attr("shop", "phone", 777));
    let e = rebase_with(&settled, &other, Nodes::Explicit).unwrap_err();
    assert!(matches!(
        conflicts(e)[..],
        [Conflict::AttributesInUse { .. }]
    ));
}

/// What else has happened makes no difference to a decision: many merges before it, commits whose times do not
/// fit to those of the merged branch, or something that one of them has made and another one has undone.
#[test]
fn a_decision_does_not_depend_on_the_rest_of_the_history() {
    let weight = |s: &Snapshot| s.weight("depot", "shop").unwrap();
    let base = shop();
    let b = version(&base, |g| g.set_weight("depot", "shop", 4));
    let mut a = version(&base, |g| {
        g.set_weight("depot", "shop", 7)?;
        g.set_node_attr("mall", "floor", 1)
    });
    for floor in 2..=40 {
        let other = version(&base, |g| g.set_node_attr("mall", "floor", floor));
        a = merge_with(&a, &other, "", None, ours()).unwrap();
    }
    let settled = merge_with(&a, &b, "", None, ours()).unwrap();
    let moved = rebase_with(&settled, &b, Nodes::Explicit).unwrap();
    assert_eq!(content(&moved), content(&settled));

    let at = |on: &Snapshot, weight: u64, time: i64| {
        let mut g = on.branch();
        g.set_weight("depot", "shop", weight).unwrap();
        g.commit_at("", time).unwrap()
    };
    let (early, late) = (at(&base, 7, 1), at(&base, 4, 2));
    let settled = merge_with(&early, &late, "", Some(3), ours()).unwrap();
    let onto = merge_with(&base, &late, "", Some(0), Nodes::Explicit).unwrap();
    let moved = rebase_with(&settled, &onto, Nodes::Explicit).unwrap();
    assert_eq!(weight(&moved), 7);

    let first = version(&base, |g| g.set_node_attr("mall", "floor", 1));
    let a = version(&first, |g| {
        g.remove_node_attr("mall", "floor")?;
        g.set_weight("depot", "shop", 7)
    });
    let b = version(&b, |g| g.set_node_attr("mall", "floor", 1));
    let settled = merge_with(&a, &b, "", None, ours()).unwrap();
    assert_eq!(
        weight(&rebase_with(&settled, &b, Nodes::Explicit).unwrap()),
        7
    );
}

/// A decision about one node or value says nothing about another one, which a commit before the merge has changed
/// for a while, by itself or by the edge between two nodes.
#[test]
fn a_decision_is_only_about_what_was_in_conflict() {
    let base = shop();
    let slower = version(&base, |g| g.set_weight("depot", "shop", 9));
    let dearer = version(&slower, price(12));
    let same = version(&dearer, price(10));
    let other = version(&version(&base, price(11)), |g| {
        g.set_weight("depot", "shop", 4)
    });
    let settled = merge_with(&same, &other, "", None, ours()).unwrap();
    assert_eq!(price_of(&settled), Some(Value::Int(11)));
    let Err(Error::ReplayConflict { version: id, .. }) =
        rebase_with(&settled, &other, Nodes::Explicit)
    else {
        panic!("nobody has decided about the price");
    };
    assert_eq!(id, dearer.version_id().to_string());

    let other = version(&base, |g| {
        g.set_node_attr("depot", "phone", 555)?;
        g.remove_node("shop")
    });
    let called = version(&base, |g| g.set_node_attr("shop", "phone", 777));
    let without = version(&called, |g| g.remove_node_attr("shop", "phone"));
    for (first, last) in [(&slower, &slower), (&called, &without)] {
        let closed = version(last, |g| g.remove_node("depot"));
        let settled = merge_with(&closed, &other, "", None, ours()).unwrap();
        assert_eq!(settled.nodes(), ["mall".into()]);
        // The merge has decided about the depot. That the other branch had closed the shop was no question.
        let e = rebase_with(&settled, &other, Nodes::Explicit).unwrap_err();
        let Error::ReplayConflict { version, conflicts } = e else {
            panic!("{e}");
        };
        assert_eq!(
            (version, conflicts.len()),
            (first.version_id().to_string(), 1)
        );
        let moved = rebase_with(&settled, &other, ours()).unwrap();
        assert_eq!(content(&moved), content(&settled));
    }
}

/// A merge without conflicts has decided nothing: what a commit before it is in conflict with is a question,
/// also if only the rule for nodes gives the merge.
#[test]
fn a_merge_without_conflicts_answers_no_question() {
    let mut g = Graph::directed();
    g.add_nodes(["p", "x", "z"]).unwrap();
    let edges = [("p", "z", 1), ("x", "p", 1), ("x", "z", 1), ("z", "z", 1)];
    g.add_edges(edges).unwrap();
    let base = g.commit("base");
    let first = version(&base, |g| g.set_weight("z", "z", 2));
    let first = version(&first, |g| {
        g.set_weight("z", "z", 1)?;
        g.remove_edge("p", "z")
    });
    let second = version(&base, |g| g.remove_edge("x", "p"));
    let other = version(&base, |g| {
        g.remove_edge("x", "z")?;
        g.set_weight("z", "z", 3)
    });
    let merged = merge_with(&first, &second, "", None, Nodes::Implied).unwrap();
    let merged = merge_with(&merged, &other, "", None, Nodes::Implied).unwrap();
    assert_eq!(merged.nodes(), ["z".into()]);
    for nodes in [Nodes::Explicit, Nodes::Implied] {
        let e = rebase_with(&merged, &other, nodes).unwrap_err();
        assert!(
            matches!(conflicts(e)[..], [Conflict::Edge { .. }]),
            "{nodes:?}"
        );
    }
}

// ------------------------------------------------------------------ RDF

const EX: &str = "PREFIX : <http://ex/>";

/// Two links that are fine one by one and a cycle together: a check has to see what a replay makes of them.
#[test]
fn a_check_sees_every_version_that_a_ref_gets() {
    let (_scratch, repo) = Scratch::new();
    let mut g = Graph::directed();
    g.add_nodes(["a", "b", "c"]).unwrap();
    let start = repo.publish("main", &g.commit("start"), None).unwrap();
    let link = |u: &str, v: &str| version(&start, |g| g.add_edge(u, v, 1));
    let mut seen = Vec::new();
    let mut publish = |version: &Snapshot| {
        let check = |version: &Snapshot| {
            seen.push(version.edge_count());
            topological_sort(version).map(drop)
        };
        let base = Some(start.commit_id());
        repo.publish_checked("main", version, base, Nodes::Explicit, check)
    };
    publish(&link("a", "b")).unwrap();
    publish(&link("b", "c")).unwrap();
    assert!(matches!(
        publish(&link("c", "a")),
        Err(Error::NotAcyclic { .. })
    ));
    // Each version first by itself, and then on top of what others have published.
    assert_eq!(seen, [1, 1, 2, 1, 3]);
    assert_eq!(repo.checkout("main").unwrap().edge_count(), 2);
}

fn triples(text: &str) -> Snapshot {
    rdf::parse(
        &format!("{EX} {text}"),
        Format::Turtle,
        &ParseOptions::default(),
        "",
    )
    .unwrap()
}

fn update(on: &Snapshot, text: &str) -> Snapshot {
    let mut w = on.branch();
    sparql::update(&mut w, &format!("{EX} {text}"), &UpdateOptions::default()).unwrap();
    w.commit(text)
}

/// The version as loading its text gives it, which is a check of its form, too.
fn text(s: &Snapshot) -> String {
    let nt = rdf::serialize(s, Format::NTriples, &Prefixes::new()).unwrap();
    let again = rdf::parse(&nt, Format::NTriples, &ParseOptions::default(), "").unwrap();
    assert_eq!(again.content_digest(), s.content_digest(), "{nt}");
    nt
}

/// The side that wins has said everything about a triple: its annotations are those that it has, in
/// whichever form either side keeps them.
#[test]
fn a_side_wins_a_triple_with_its_annotations() {
    let base = triples(r#":flu :seenIn :kobe {| :note "a" |} . :mumps :seenIn :kyoto ."#);
    let deleted = update(
        &base,
        "DELETE { :flu :seenIn :kobe . ?r ?p ?o } WHERE { :flu :seenIn :kobe ~ ?r . ?r ?p ?o }",
    );
    let more = update(
        &base,
        r#"INSERT DATA { :flu :seenIn :kobe {| :note "b" |} }"#,
    );
    let other = update(
        &base,
        r#"DELETE { ?r :note ?o } INSERT { ?r :note "c" } WHERE { ?r :note ?o }"#,
    );
    let another = update(
        &base,
        r#"DELETE { ?r :note ?o } INSERT { ?r :note "d" } WHERE { ?r :note ?o }"#,
    );
    assert_eq!(
        text(&deleted),
        "<http://ex/mumps> <http://ex/seenIn> <http://ex/kyoto> .\n"
    );
    assert_eq!(text(&more).matches("note").count(), 2);
    let mut settled = 0;
    let versions = [&deleted, &more, &other, &another];
    for a in versions {
        for b in versions.into_iter().filter(|b| !std::ptr::eq(*b, a)) {
            if merge_with(a, b, "", None, Nodes::Implied).is_ok() {
                continue;
            }
            settled += 1;
            let implied = |options: MergeOptions<'static>| options.with_nodes(Nodes::Implied);
            let won = merge_with(a, b, "", None, implied(ours())).unwrap();
            assert_eq!(text(&won), text(a));
            let lost = merge_with(a, b, "", None, implied(theirs())).unwrap();
            assert_eq!(text(&lost), text(b));
        }
    }
    assert_eq!(
        settled, 8,
        "deleted against the three others, and the two changed ones"
    );
}

/// One triple, asserted or not, with some of three annotations.
fn said(bits: usize) -> String {
    let notes = ["a", "b", "c"].into_iter().enumerate();
    let notes = notes.filter(|(i, _)| bits & (1 << i) != 0);
    if bits & 8 == 0 {
        let notes = notes.map(|(_, note)| format!("<< :s :p :o >> :note \"{note}\" . "));
        return notes.collect();
    }
    let notes = notes.map(|(_, note)| format!("{{| :note \"{note}\" |}} "));
    format!(":s :p :o {} .", notes.collect::<String>())
}

/// What a version says of it, in the same way.
fn read(s: &Snapshot) -> usize {
    let text = text(s);
    let asserted = text.starts_with("<http://ex/s> ") || text.contains("\n<http://ex/s> ");
    let notes = ["a", "b", "c"].into_iter().enumerate();
    let notes = notes.filter(|(_, note)| text.contains(&format!("\"{note}\"")));
    notes.fold(usize::from(asserted) * 8, |bits, (i, _)| bits | (1 << i))
}

/// Two sides have merged the same branches about a triple, each in an order of its own, and have other numbers of
/// equal annotations then. No commit tells which one is right, so a merge of the two has decided it. Later merges
/// must know that, also if a repository has made the merge again.
#[test]
fn a_merge_about_a_triple_counts_the_same_after_a_load() {
    let noted = |notes: &str| {
        let notes = notes
            .chars()
            .map(|note| format!("{{| :note \"{note}\" |}} "));
        format!(":s :p :o {} .", notes.collect::<String>())
    };
    let set = |on: &Snapshot, notes: &str| {
        let text = format!("CLEAR DEFAULT ; INSERT DATA {{ {} }}", noted(notes));
        update(on, &text)
    };
    let both = |a: &Snapshot, b: &Snapshot| merge_with(a, b, "", None, Nodes::Implied).unwrap();
    let count = |s: &Snapshot| ["\"a\"", "\"c\""].map(|note| text(s).matches(note).count());
    let start = triples(&noted("a"));
    let (one, two) = (set(&start, "c"), set(&start, "aaa"));
    let one_more = set(&one, "aac");
    let few = both(&both(&two, &one), &one_more);
    let many = both(&two, &one_more);
    let decided = both(&many, &few);
    let later = set(&both(&one_more, &two), "aaacc");
    let counts = [&few, &many, &decided, &later].map(count);
    assert_eq!(counts, [[2, 1], [3, 1], [2, 1], [3, 2]]);
    assert_eq!(count(&both(&later, &decided)), [2, 2]);

    let (_dir, repo) = Scratch::new();
    let ids = [&later, &decided].map(|s| repo.store(s).unwrap());
    let repo = Repository::open(repo.path()).unwrap();
    let [later, decided] = ids.map(|id| repo.load(id).unwrap());
    assert_eq!(count(&both(&later, &decided)), [2, 2]);
}

/// A change set knows only what it changes. But what it says about a triple wins or loses as a whole, as
/// far as it goes: whether the triple is asserted, and the annotations that come or go.
#[test]
fn a_change_set_wins_or_loses_a_triple_as_a_whole() {
    let mut settled = 0;
    for before in 0..16 {
        let base = triples(&said(before));
        assert_eq!(read(&base), before);
        let versions: Vec<Snapshot> = (0..16)
            .map(|bits| {
                update(
                    &base,
                    &format!("CLEAR DEFAULT ; INSERT DATA {{ {} }}", said(bits)),
                )
            })
            .collect();
        for (i, a) in versions.iter().enumerate() {
            for (j, b) in versions
                .iter()
                .enumerate()
                .filter(|(j, _)| (i + j) % ONE_IN == 0)
            {
                let changes = diff(&base, b).unwrap();
                let apply = |options: MergeOptions<'static>| {
                    let mut w = a.branch();
                    w.apply_diff_with(&changes, options.with_nodes(Nodes::Implied))?;
                    Ok::<_, Error>(w.commit(""))
                };
                if apply(MergeOptions::new()).is_ok() {
                    continue;
                }
                settled += 1;
                let context = format!("{before:04b}: {i:04b}, {j:04b}");
                assert_eq!(text(&apply(ours()).unwrap()), text(a), "{context}");
                let lost = read(&apply(theirs()).unwrap());
                let (come, gone) = (j & !before, before & !j);
                assert_eq!(lost & 8, j & 8, "{context}: {lost:04b}");
                assert_eq!(
                    (lost & come & 7, lost & gone & 7),
                    (come & 7, 0),
                    "{context}: {lost:04b}"
                );
                assert_eq!(lost & !(i | j), 0, "{context}: {lost:04b}");

                let on = a.version_id();
                let amend = |options: MergeOptions<'static>| {
                    let options = options.with_nodes(Nodes::Implied);
                    text(&amend_with(a, on, &changes, "", options).unwrap())
                };
                assert_eq!(amend(ours()), text(a), "{context}");
                assert_eq!(
                    amend(theirs()),
                    text(&apply(theirs()).unwrap()),
                    "{context}"
                );
            }
        }
    }
    assert!(settled * ONE_IN > 400, "{settled}");
}

/// A merge that has settled a conflict about a triple is made again on other versions: beside it, after what
/// it has merged, on that itself, and where that was taken back.
#[test]
fn a_settled_merge_of_triples_is_made_again() {
    let set = |on: &Snapshot, text: &str| {
        update(on, &format!("CLEAR DEFAULT ; INSERT DATA {{ {text} }}"))
    };
    let more = |on: &Snapshot| update(on, "INSERT DATA { :z :p :z }");
    let implied = |options: MergeOptions<'static>| options.with_nodes(Nodes::Implied);
    let mut settled = 0;
    for before in 0..16 {
        let base = triples(&said(before));
        let versions: Vec<Snapshot> = (0..16).map(|bits| set(&base, &said(bits))).collect();
        for (i, a) in versions.iter().enumerate() {
            let others = versions.iter().enumerate();
            for (j, b) in others.filter(|(j, _)| (i + j) % (2 * ONE_IN) == 0) {
                if merge_with(a, b, "", None, Nodes::Implied).is_ok() {
                    continue;
                }
                settled += 1;
                let undone = set(b, &format!("{} :z :p :z .", said(before)));
                for rule in [ours, theirs] {
                    let made = merge_with(a, b, "", None, implied(rule())).unwrap();
                    let moved = |onto: &Snapshot| {
                        let moved = rebase_with(&made, onto, Nodes::Implied);
                        moved.unwrap_or_else(|e| panic!("{before:04b}: {i:04b}, {j:04b}: {e}"))
                    };
                    let context = format!("{before:04b}: {i:04b}, {j:04b}: {:04b}", read(&made));
                    assert_eq!(text(&moved(b)), text(&made), "{context}");
                    for onto in [more(&base), more(b)] {
                        assert_eq!(text(&moved(&onto)), text(&more(&made)), "{context}");
                    }
                    assert_eq!(text(&moved(&undone)), text(&more(a)), "undone, {context}");
                }
            }
        }
    }
    assert!(settled * ONE_IN > 200, "{settled}");
}

/// If the new base says something else about the triple than the merge has seen, that is a new conflict: the rule
/// decides as in a new merge.
#[test]
fn an_annotation_that_was_taken_back_stays_away() {
    let rule = |r: Resolution| MergeOptions::from(Nodes::Implied).with_resolution(r);
    let note = |n: &str| format!("{EX} INSERT DATA {{ :s :p :o {{| :n \"{n}\" |}} }}");
    let base = triples(":s :p :o {| :n \"a\" |} . :x :y :z .");
    let gone = update(&base, &format!("{EX} DELETE WHERE {{ :s :p :o }}"));
    let b = update(&base, &note("b"));
    let c = update(&b, &note("c"));
    let settled = merge_with(&gone, &c, "", None, rule(Resolution::Theirs)).unwrap();
    let notes = |s: &Snapshot| -> String {
        let text = text(s);
        let notes = ["a", "b", "c", "d"].into_iter();
        notes
            .filter(|n| text.contains(&format!("\"{n}\"")))
            .collect()
    };
    assert_eq!(notes(&settled), "abc");
    // Others have taken back the first one of the two that they had added.
    let onto = revert_with(&b, b.version_id(), "", Nodes::Implied).unwrap();
    let moved = rebase_with(&settled, &onto, Nodes::Implied).unwrap();
    assert_eq!([notes(&onto), notes(&moved)], ["a", "ac"]);
    // Another one that they have added is a question, and whoever decides against it does not get it back.
    let onto = update(&b, &note("d"));
    let mut asked = 0;
    let removal = MergeOptions::from(Nodes::Implied).with_resolver(|_| {
        asked += 1;
        Ok(Resolution::Theirs)
    });
    let moved = rebase_with(&settled, &onto, removal).unwrap();
    assert_eq!((notes(&moved), asked), ("abc".into(), 1));
}

#[test]
fn another_annotation_of_a_triple_is_another_conflict() {
    let implied = |options: MergeOptions<'static>| options.with_nodes(Nodes::Implied);
    let set = |on: &Snapshot, bits| {
        update(
            on,
            &format!("CLEAR DEFAULT ; INSERT DATA {{ {} }}", said(bits)),
        )
    };
    let mut asked = 0;
    for before in 0..16 {
        let base = triples(&said(before));
        for (i, j) in (0..16).flat_map(|i| (0..16).map(move |j| (i, j))) {
            let (a, b) = (set(&base, i), set(&base, j));
            if (before + i + j) % 4 != 0 || merge_with(&a, &b, "", None, Nodes::Implied).is_ok() {
                continue;
            }
            for (decides, rule) in [(ours as fn() -> _, theirs as fn() -> _), (theirs, ours)] {
                let made = merge_with(&a, &b, "", None, implied(decides())).unwrap();
                let others = (0..16).filter(|other| *other != i);
                for other in others.filter(|other| (before + other) % ONE_IN == 3 % ONE_IN) {
                    let onto = set(&a, other);
                    let is_new = merge_with(&onto, &b, "", None, Nodes::Implied).is_err();
                    asked += usize::from(is_new);
                    let context = format!("{before:04b}: {i:04b}, {j:04b}, {other:04b}");
                    assert_eq!(
                        rebase_with(&made, &onto, Nodes::Implied).is_err(),
                        is_new,
                        "{context}"
                    );
                    let moved = rebase_with(&made, &onto, implied(rule())).unwrap();
                    let fresh = merge_with(&onto, &b, "", None, implied(rule())).unwrap();
                    assert_eq!(text(&moved), text(&fresh), "{context}");
                }
            }
        }
    }
    assert!(asked * ONE_IN > 400, "{asked}");
}
