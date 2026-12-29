//! Conflicts that a rule settles (`MergeOptions`): random versions of every kind of graph against a model of the
//! definition, each function by example, and what later merges make of such a merge.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use chronograph_core::rdf::{self, Format, ParseOptions, Prefixes};
use chronograph_core::sparql::{self, UpdateOptions};
use chronograph_core::{
    Attrs, Conflict, Error, Graph, MergeOptions, Nodes, Repository, Resolution, Result, Snapshot,
    Value, amend_with, diff, merge, merge_bases, merge_changes_with, merge_with, rebase_with,
    revert_with, topological_sort,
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
        for seed in 0..(3_000 / ONE_IN) as u64 {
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
        for seed in 0..(400 / ONE_IN) as u64 {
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
        for seed in 0..(1_500 / ONE_IN) as u64 {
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
        for seed in 0..(1_000 / ONE_IN) as u64 {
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
