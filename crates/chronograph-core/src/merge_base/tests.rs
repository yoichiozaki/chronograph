//! Merges against their definition, on random histories; and the work that they take.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::graph::{Merging, work};
use crate::symbols::Handle;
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
    /// The annotations of triples, each as an element ([`note`]).
    notes: Content,
    parent: Option<usize>,
    merged: Option<usize>,
    /// The versions that this one contains, by their numbers.
    holds: BTreeSet<usize>,
    /// For a merge: whether it is the one of its two versions, and every difference between them comes
    /// from a commit of either.
    explained: bool,
    /// For a merge that is so only if nodes follow from their edges: the nodes, and the parallel edges
    /// of annotated triples, that it has changed itself, which is not said of them above.
    own: BTreeSet<Element>,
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
    /// The merged content, with the values of ours where there is a conflict.
    content: Content,
    /// The nodes in the merge if each one is decided by itself, whatever the rule.
    nodes: BTreeSet<Element>,
    /// The parallel edges that are not what they are if each one is decided by itself, because
    /// annotations are elements.
    own_edges: BTreeSet<Element>,
    /// Whether one of several equal annotations has got the number of another one, which is gone.
    renumbered: bool,
}

/// The node IDs of the subject and the object of a triple without blank nodes, and its edge key.
type Triple = (String, String, String);

/// What an annotation says, as Turtle, and its number among those that say the same.
type Note = (String, usize);

/// What a version says about a triple.
#[derive(Clone, Debug, Default, PartialEq)]
struct Said {
    record: Option<Value>,
    /// The annotations, with the parallel edges of their reifiers if they have any.
    notes: BTreeMap<Note, Content>,
}

impl Said {
    fn add(&mut self, mut says: Vec<String>, edges: Content) {
        says.sort();
        let says = says.join(" ; ");
        let copy = self.notes.keys().filter(|(other, _)| *other == says);
        let copy = copy.count();
        self.notes.insert((says, copy), edges);
    }
}

/// What a content says about triples without blank nodes: they have predicates `urn:..`, and strings as
/// annotations. A reifier that says something else as well, or that another triple mentions, is a node
/// like any other.
fn statements(content: &Content) -> BTreeMap<Triple, Said> {
    let mut out: BTreeMap<Triple, Said> = BTreeMap::new();
    let mut nodes: BTreeMap<&str, Content> = BTreeMap::new();
    let mut mentioned = BTreeSet::new();
    let is_blank = |id: &str| id.starts_with("_:");
    for (x, value) in content {
        let (u, Some(v), Some(key)) = x else { continue };
        if is_blank(v) {
            mentioned.insert(&**v);
        }
        if is_blank(u) {
            let edges = nodes.entry(u).or_default();
            edges.insert(x.clone(), value.clone());
        } else if key.starts_with("urn:") && !is_blank(v) {
            let said = out.entry((u.clone(), v.clone(), key.clone())).or_default();
            said.record = Some(value.clone());
            let (_, attrs) = crate::multi::decode_record(value).unwrap();
            let says = attrs.iter().map(|(p, value)| match value {
                Value::Str(s) => format!("<{p}> \"{s}\""),
                other => panic!("{other:?}"),
            });
            if !attrs.is_empty() {
                said.add(says.collect(), Content::new());
            }
        }
    }
    for (_, edges) in nodes.into_iter().filter(|(id, _)| !mentioned.contains(id)) {
        let (mut about, mut says) = (None, Vec::new());
        for (_, v, key) in edges.keys() {
            let (v, key) = (v.as_ref().unwrap(), key.as_ref().unwrap());
            let (p, graph) = key
                .split_once(' ')
                .map_or((&**key, None), |(p, g)| (p, Some(g)));
            if p == rdf::RDF_REIFIES {
                let triple = v.strip_prefix("<<( <").unwrap();
                let (s, rest) = triple.split_once("> <").unwrap();
                let (p, o) = rest.split_once("> ").unwrap();
                let o = o.strip_suffix(" )>>").unwrap().trim_matches(['<', '>']);
                let key = graph.map_or(p.to_string(), |g| format!("{p} {g}"));
                about = Some((s.to_string(), o.to_string(), key));
            } else {
                says.push(v.starts_with('"').then(|| format!("<{p}> {v}")));
            }
        }
        if let (Some(about), Some(says)) = (about, says.into_iter().collect::<Option<Vec<_>>>())
            && !says.is_empty()
        {
            out.entry(about).or_default().add(says, edges);
        }
    }
    out
}

/// The element that an annotation of a triple is.
fn note(t: &Triple, n: &Note) -> Element {
    (
        "annotation".into(),
        Some(format!("{t:?}")),
        Some(format!("{n:?}")),
    )
}

/// The parallel edges with which a loaded document says this about a triple.
fn as_loaded((s, o, key): &Triple, asserted: bool, notes: &BTreeSet<Note>) -> Content {
    let (p, graph) = key
        .split_once(' ')
        .map_or((&**key, None), |(p, g)| (p, Some(g)));
    let o = if o.starts_with('"') {
        o.clone()
    } else {
        format!("<{o}>")
    };
    let triple = format!("<{s}> <{p}> {o}");
    let mut text = String::new();
    if asserted {
        let notes = notes.iter().map(|(says, _)| format!(" {{| {says} |}}"));
        text = format!("{triple}{} .", notes.collect::<String>());
    } else {
        for (says, _) in notes {
            text += &format!("[] <{}> <<( {triple} )>> ; {says} .", rdf::RDF_REIFIES);
        }
    }
    if let Some(graph) = graph {
        text = format!("GRAPH <{graph}> {{ {text} }}");
    }
    let options = rdf::ParseOptions::default();
    let mut content = content(&rdf::parse(&text, rdf::Format::TriG, &options, "").unwrap());
    content.retain(|x, _| !is_node(x));
    content
}

fn node(id: &str) -> Element {
    (id.to_string(), None, None)
}

fn is_node(x: &Element) -> bool {
    x.1.is_none() && x.2.is_none()
}

/// The nodes of a content that an edge or an attribute holds.
fn held(content: &Content, multi: bool) -> BTreeSet<Element> {
    let mut out = BTreeSet::new();
    for (u, v, k) in content.keys() {
        match (v, k) {
            // The parallel edges of a multigraph are attributes of the pair; otherwise an attribute
            // of an edge is not the edge.
            (Some(v), k) if k.is_some() == multi => out.extend([node(u), node(v)]),
            (None, Some(_)) => drop(out.insert(node(u))),
            _ => {}
        }
    }
    out
}

/// The nodes of a content that stand alone.
fn alone(content: &Content, multi: bool) -> BTreeSet<Element> {
    let held = held(content, multi);
    let nodes = content.keys().filter(|x| is_node(x) && !held.contains(x));
    nodes.cloned().collect()
}

impl History {
    fn push(&mut self, version: Snapshot, parent: Option<usize>, merged: Option<usize>) {
        let mut holds = BTreeSet::from([self.0.len()]);
        for link in [parent, merged].into_iter().flatten() {
            holds.extend(&self.0[link].holds);
        }
        let content = content(&version);
        let notes = statements(&content).into_iter().flat_map(|(t, said)| {
            let notes = said.notes.into_keys();
            notes.map(move |n| (note(&t, &n), Value::Bool(true)))
        });
        self.0.push(Made {
            notes: notes.collect(),
            content,
            version,
            parent,
            merged,
            holds,
            explained: false,
            own: BTreeSet::new(),
        });
        let v = self.0.len() - 1;
        if merged.is_some() {
            (self.0[v].explained, self.0[v].own) = self.explain(v);
        }
    }

    fn is_multi(&self) -> bool {
        self.0[0].version.is_multigraph()
    }

    /// The merge of the two versions that merge `v` was made of.
    fn again(&self, v: usize, nodes: Nodes) -> Outcome {
        let (parent, merged) = (self.0[v].parent.unwrap(), self.0[v].merged.unwrap());
        self.merge(
            &self.0[parent].content,
            &self.0[parent].holds,
            merged,
            nodes,
        )
    }

    /// The rule with which a merge of its two versions has the content of merge `v`.
    fn made_with(&self, v: usize) -> Option<Nodes> {
        [Nodes::Explicit, Nodes::Implied]
            .into_iter()
            .find(|&nodes| {
                let made = self.again(v, nodes);
                made.conflicts.is_empty() && made.content == self.0[v].content
            })
    }

    /// Whether merge `v` is explained, and what it has changed itself.
    fn explain(&self, v: usize) -> (bool, BTreeSet<Element>) {
        let [p, q] = [self.0[v].parent, self.0[v].merged].map(|link| &self.0[link.unwrap()]);
        // The elements that differ although no commit has changed them that one side alone contains.
        let mut without_author = p.content.keys().chain(q.content.keys()).filter(|x| {
            p.content.get(x) != q.content.get(x)
                && !self.has_changed(&p.holds, &q.holds, x)
                && !self.has_changed(&q.holds, &p.holds, x)
        });
        let made = self.made_with(v).map(|rule| self.again(v, rule));
        match made.filter(|made| !made.renumbered) {
            Some(made) if without_author.next().is_none() => {
                // With the ordinary rule, there is nothing of the kind.
                let there = self.0[v].content.keys().filter(|x| is_node(x)).cloned();
                (true, &(&there.collect() ^ &made.nodes) | &made.own_edges)
            }
            _ => (false, BTreeSet::new()),
        }
    }

    /// Whether a commit has changed `x` that is among `holds` and not among `others`. A merge has no
    /// changes of its own but those that it knows, unless it is not explained: then it can have changed
    /// everything.
    fn has_changed(&self, holds: &BTreeSet<usize>, others: &BTreeSet<usize>, x: &Element) -> bool {
        holds.difference(others).any(|&v| {
            let made = &self.0[v];
            let before = made.parent.and_then(|p| self.value(p, x));
            match made.merged {
                Some(_) => !made.explained || made.own.contains(x),
                None => self.value(v, x) != before,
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
        let made = &self.0[v];
        made.content.get(x).or_else(|| made.notes.get(x)).cloned()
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
    fn merge(&self, ours: &Content, holds: &BTreeSet<usize>, b: usize, nodes: Nodes) -> Outcome {
        let mut out = Outcome {
            changed: BTreeMap::new(),
            conflicts: BTreeSet::new(),
            content: ours.clone(),
            nodes: BTreeSet::new(),
            own_edges: BTreeSet::new(),
            renumbered: false,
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
        out.nodes = out.content.keys().filter(|x| is_node(x)).cloned().collect();
        if nodes == Nodes::Implied {
            self.settle_annotations(ours, holds, b, &mut out);
            self.follow_edges(ours, &self.0[b].content, &mut out);
        }
        out
    }

    /// Decides again about the triples that the two sides annotate, with every annotation as an element,
    /// and puts what comes out into the form that loading gives it. A conflict about the parallel edge
    /// of a triple is none if the common version, whose value of it is known, asserts the triple as
    /// both sides do, and one of them still has an annotation of it.
    fn settle_annotations(
        &self,
        ours: &Content,
        holds: &BTreeSet<usize>,
        b: usize,
        out: &mut Outcome,
    ) {
        let [mine, other] = [ours, &self.0[b].content].map(statements);
        let triples: BTreeSet<&Triple> = mine.keys().chain(other.keys()).collect();
        let there = || Some(Value::Bool(true));
        for t in triples {
            let nothing = Said::default();
            let [now, after] = [&mine, &other].map(|all| all.get(t).unwrap_or(&nothing));
            if now == after {
                continue;
            }
            let record: Element = (t.0.clone(), Some(t.1.clone()), Some(t.2.clone()));
            let decision =
                (now.record != after.record).then(|| self.decide(&now.record, holds, b, &record));

            let (mut result, mut in_base) = (BTreeSet::new(), BTreeSet::new());
            for n in now.notes.keys().chain(after.notes.keys()) {
                let x = note(t, n);
                let [mine, other] = [now, after].map(|said| said.notes.contains_key(n));
                let (stays, was) = if mine == other {
                    let base = match self.best(holds, &self.0[b].holds)[..] {
                        [base] => Some(self.value(base, &x)),
                        ref several => self.base(several, &x),
                    };
                    (true, base == Some(there()))
                } else {
                    match self.decide(&there().filter(|_| mine), holds, b, &x) {
                        Decision::Keep => (mine, other),
                        Decision::Take => (other, mine),
                        // Nobody knows which side is out of date.
                        Decision::Conflict(_) => (true, false),
                    }
                };
                for (set, has) in [(&mut result, stays), (&mut in_base, was)] {
                    if has {
                        set.insert(n.clone());
                    }
                }
            }

            // The parallel edges of the triple and of its reifiers.
            let edges = |said: &Said| -> Content {
                let record = said
                    .record
                    .iter()
                    .map(|value| (record.clone(), value.clone()));
                record
                    .chain(
                        said.notes
                            .values()
                            .flatten()
                            .map(|(x, y)| (x.clone(), y.clone())),
                    )
                    .collect()
            };
            let (before, theirs) = (edges(now), edges(after));
            let single: Content = {
                let known: BTreeSet<&Element> = before.keys().chain(theirs.keys()).collect();
                let own = out.content.iter().filter(|(x, _)| known.contains(x));
                own.map(|(x, y)| (x.clone(), y.clone())).collect()
            };
            let lifted = |base: &Option<Option<Value>>| {
                let asserted = matches!(base, Some(Some(_)));
                let both = now.record.is_some() && after.record.is_some();
                asserted && both && !in_base.is_empty()
            };
            let conflict = matches!(&decision, Some(Decision::Conflict(base)) if !lifted(base));
            let then = if conflict {
                // The record stays as it is, and with it the annotation in it. Those in triples come
                // and go, unless they are in the record of the common version or of the other side.
                let mut then = before.clone();
                let base = match &decision {
                    Some(Decision::Conflict(Some(Some(base)))) => {
                        let mut all = statements(&Content::from([(record.clone(), base.clone())]));
                        all.remove(t).unwrap_or_default()
                    }
                    _ => Said::default(),
                };
                for (n, edges) in &now.notes {
                    if !result.contains(n) && !base.notes.contains_key(n) {
                        then.retain(|x, _| !edges.contains_key(x));
                    }
                }
                for (n, edges) in &after.notes {
                    if !now.notes.contains_key(n) && result.contains(n) {
                        then.extend(edges.clone());
                    }
                }
                then
            } else {
                let asserted = match &decision {
                    Some(Decision::Take | Decision::Conflict(_)) => after.record.is_some(),
                    Some(Decision::Keep) | None => now.record.is_some(),
                };
                let mut numbered = BTreeSet::new();
                for (says, _) in &result {
                    let copy = numbered.iter().filter(|(other, _)| other == says).count();
                    numbered.insert((says.clone(), copy));
                }
                out.renumbered |= numbered != result;
                as_loaded(t, asserted, &numbered)
            };

            let changed = out.changed.remove(&record).filter(|_| conflict);
            let was_conflict = out.conflicts.contains(&record) && !conflict;
            if !conflict {
                out.conflicts.remove(&record);
                let all = single.keys().chain(then.keys()).chain([&record]);
                let own = all
                    .filter(|x| single.get(*x) != then.get(*x) || (was_conflict && **x == record));
                out.own_edges.extend(own.cloned());
            }
            for x in before.keys().chain(theirs.keys()).chain(then.keys()) {
                out.content.remove(x);
                out.changed.remove(x);
                let [now, after] = [&before, &then].map(|edges| edges.get(x).cloned());
                if now != after {
                    out.changed.insert(x.clone(), (Some(now), after));
                }
            }
            out.content.extend(then);
            if let Some(changed) = changed {
                out.changed.insert(record, changed);
            }
        }
    }

    /// Makes the nodes of a merge of `theirs` into `ours` follow from their edges: they are those that
    /// an edge or an attribute holds, and those that stood alone in one version and are there if each
    /// one is decided by itself.
    fn follow_edges(&self, ours: &Content, theirs: &Content, out: &mut Outcome) {
        let multi = self.is_multi();
        let mut nodes = held(&out.content, multi);
        let there = |x: &Element| ours.contains_key(x);
        // An edge is not gone as long as it has an attribute, which is a conflict then.
        for (u, v, k) in out.content.keys() {
            if let (Some(v), Some(_)) = (v, k)
                && there(&(u.clone(), Some(v.clone()), None))
            {
                nodes.extend([node(u), node(v)]);
            }
        }
        let stayed = alone(ours, multi);
        let came = alone(theirs, multi).into_iter().filter(|x| !there(x));
        let mut lone: BTreeSet<Element> = stayed.into_iter().chain(came).collect();
        lone.retain(|x| out.nodes.contains(x));
        nodes.extend(lone);
        out.content.retain(|x, _| !is_node(x));
        out.changed.retain(|x, _| !is_node(x));
        let known = ours.keys().chain(&nodes).filter(|x| is_node(x));
        let known: BTreeSet<Element> = known.cloned().collect();
        for x in known {
            let [now, after] = [there(&x), nodes.contains(&x)];
            let value = |there: bool| there.then_some(Value::Bool(true));
            if now != after {
                let change = (Some(value(now)), value(after));
                out.changed.insert(x.clone(), change);
            }
            if after {
                out.content.insert(x, Value::Bool(true));
            }
        }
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

/// A random edit that leaves no node alone, as an update of RDF: an edge comes with its ends, and a
/// node goes with the last edge or attribute that it has. There is room for few edges, so that
/// branches often take the last one of a node, or one of the last two each.
fn edit_edges(rng: &mut Rng, g: &mut Graph) {
    let ids = ["a", "b", "c", "d"];
    let i = rng.below(4) as usize;
    let (u, v) = (ids[i], ids[(i + 1) % 4]);
    let (k, w) = (rng.pick(&["k", "l"]), rng.below(4));
    let value = weight(w);
    let change = rng.below(3) == 0;
    if rng.below(8) == 0 {
        let _ = match g.has_node(u) && (change || g.node_attrs(u).unwrap().is_empty()) {
            true => g.set_node_attr(u, "k", value),
            false => g.remove_node_attr(u, "k"),
        };
    } else if g.is_multigraph() {
        for n in [u, v] {
            let _ = g.add_node(n);
        }
        let new = g.add_parallel_edge(u, v, Some(k), w, Attrs::new());
        new.map(drop)
            .or_else(|_| match change {
                true => g.set_parallel_edge(u, v, k, w, [("n", value)]),
                false => g.remove_parallel_edge(u, v, k),
            })
            .unwrap();
    } else if g.has_node(u) && g.has_node(v) && g.has_edge(u, v) {
        match (change, k) {
            (false, _) => g.remove_edge(u, v),
            (true, "k") => g.set_weight(u, v, w),
            (true, _) => g.set_edge_attr(u, v, k, value),
        }
        .unwrap();
    } else {
        for n in [u, v] {
            let _ = g.add_node(n);
        }
        g.add_edge(u, v, w).unwrap();
    }
    for id in ids {
        if g.find(id).is_some_and(|h| g.state.is_alone(h)) {
            g.remove_node(id).unwrap();
        }
    }
}

/// A random update of one of a few triples and its annotations, mostly the same one.
fn edit_annotations(rng: &mut Rng, g: &mut Graph) {
    let mut triple = "<urn:s> <urn:p> \"o\"";
    let (mut open, mut close) = ("", "");
    if rng.below(3) == 0 {
        triple = rng.pick(&[triple, "<urn:s> <urn:p> <urn:s>"]);
        if rng.below(2) == 0 {
            (open, close) = ("GRAPH <urn:g> {", "}");
        }
    }
    let says = rng.pick(&[
        "<urn:note> \"a\"",
        "<urn:note> \"a\"",
        "<urn:note> \"b\"",
        "<urn:note> \"c\" ; <urn:by> \"d\"",
    ]);
    let reifies = format!("<{}> <<( {triple} )>>", rdf::RDF_REIFIES);
    let insert = |what: &str| format!("INSERT DATA {{ {open} {what} {close} }}");
    let delete = |what: &str| {
        let all = format!("{{ {open} {what} {close} }}");
        format!("DELETE {all} WHERE {all}")
    };
    let take_all = delete(&format!("?r ?p ?o . ?r {reifies}"));
    let annotated = format!("{triple} {{| {says} |}}");
    // One that is no annotation alone.
    let more = format!("{reifies} ; <urn:source> <urn:x>");
    let text = match rng.below(20) {
        0..5 => insert(&annotated),
        5..7 => insert(&format!("[] {reifies} ; {says}")),
        7..9 => insert(triple),
        9 => format!("DELETE DATA {{ {open} {triple} {close} }}"),
        10 => format!("{take_all} ; DELETE DATA {{ {open} {triple} {close} }}"),
        11..14 => format!("{take_all} ; {}", insert(&annotated)),
        14 => insert(&format!("[] {more}")),
        15 => delete(&format!("?r ?p ?o . ?r {more}")),
        16 => insert(&format!("<urn:s> <urn:says> [ {reifies} ; {says} ]")),
        _ => delete(&format!("?r ?p ?o . ?r {reifies} ; {says}")),
    };
    crate::sparql::update(g, &text, &crate::sparql::UpdateOptions::default()).unwrap();
}

/// What the commits of a random history do.
#[derive(Clone, Copy, PartialEq)]
enum Edits {
    /// Anything, also with nodes that stand alone.
    Any,
    Edges,
    Annotations,
}

impl Edits {
    fn apply(self, rng: &mut Rng, g: &mut Graph) {
        match self {
            Edits::Any => edit(rng, g),
            Edits::Edges => edit_edges(rng, g),
            Edits::Annotations => edit_annotations(rng, g),
        }
    }
}

/// One of the rules that a history is made with.
fn any_rule(rng: &mut Rng, rules: &[Nodes]) -> Nodes {
    match *rules {
        [only] => only,
        _ => rules[rng.below(rules.len() as u64) as usize],
    }
}

/// A history of about `steps` versions: commits, reverts of what the version contains, merges of
/// any two versions (also back and forth, and of merges), branches with merges that are rebased and,
/// if `foreign`, merges that keep anything of their two sides. All but the last use one of `rules`.
fn random_history(
    rng: &mut Rng,
    steps: usize,
    multi: bool,
    foreign: bool,
    rules: &[Nodes],
    edits: Edits,
) -> History {
    let edit = |rng: &mut Rng, g: &mut Graph| edits.apply(rng, g);
    let directed = edits == Edits::Annotations || rng.below(2) == 0;
    let mut g = if multi {
        Graph::new_multi(directed)
    } else {
        Graph::new(directed)
    };
    if edits != Edits::Annotations {
        g.add_nodes(["a", "b"]).unwrap();
    }
    if rules.contains(&Nodes::Implied) {
        (0..4).for_each(|_| edit(rng, &mut g));
    }
    let mut history = History::default();
    history.push(g.commit("root"), None, None);
    while history.0.len() < steps {
        let n = history.0.len() as u64;
        // Mostly recent versions, so that the histories get deep.
        let mut any = || (n - 1 - rng.below(n).min(rng.below(n.min(7)))) as usize;
        let (from, mut other) = (any(), any());
        if rules.contains(&Nodes::Implied) {
            // Rather two that have diverged.
            for _ in 0..4 {
                let [a, b] = [from, other].map(|v| &history.0[v].holds);
                if !a.is_subset(b) && !b.is_subset(a) {
                    break;
                }
                other = any();
            }
        }
        let (ours, theirs) = (
            history.0[from].version.clone(),
            history.0[other].version.clone(),
        );
        let rule = any_rule(rng, rules);
        match rng.below(12) {
            0..4 => {
                let mut w = ours.branch();
                (0..1 + rng.below(3)).for_each(|_| edit(rng, &mut w));
                history.push(w.commit("commit"), Some(from), None);
            }
            4..6 => {
                let held: Vec<usize> = history.0[from].holds.iter().copied().collect();
                let undone = held[rng.below(held.len() as u64) as usize];
                let undone = history.0[undone].version.version_id();
                if let Ok(s) = revert_with(&ours, undone, "undo", rule) {
                    history.push(s, Some(from), None);
                }
            }
            6 => history.rebase(from, other, rule),
            // Two versions merge each other.
            8..10 => {
                history.meet(from, other, rule);
                history.meet(other, from, rule);
            }
            7 if foreign => {
                let mut w = ours.branch();
                (0..rng.below(3)).for_each(|_| edit(rng, &mut w));
                w.merging = Some(Merging::unexplained(&theirs));
                history.push(w.commit("foreign"), Some(from), Some(other));
                if history.0.last().unwrap().explained {
                    history.0.pop(); // the same as a merge of this library
                }
            }
            _ => {
                if let Ok(s) = merge_with(&ours, &theirs, "merge", None, rule) {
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
    fn meet(&mut self, mut a: usize, b: usize, rule: Nodes) {
        let mut ours = self.0[a].version.clone();
        let theirs = self.0[b].version.clone();
        if let Err(Error::MergeConflict(conflicts)) = merge_with(&ours, &theirs, "", None, rule) {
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
            if w.apply_diff_with(&d, rule).is_err() {
                return;
            }
            ours = w.commit("take theirs");
            self.push(ours.clone(), Some(a), None);
            a = self.0.len() - 1;
        }
        if let Ok(merged) = merge_with(&ours, &theirs, "meet", None, rule) {
            self.push(merged, Some(a), Some(b));
        }
    }

    /// Rebases version `from` onto version `onto`, and checks that against its definition: what
    /// `onto` does not contain is made again, a commit with its own changes, and a merge as one
    /// that knows of the merged version what the new and the old parent know. Nodes follow from their
    /// edges in a merge that was made like that, too, whatever `rule` says.
    fn rebase(&mut self, from: usize, onto: usize, rule: Nodes) {
        let line = |v: usize| std::iter::successors(Some(v), |&v| self.0[v].parent);
        let known = &self.0[onto].holds;
        let mut path: Vec<usize> = line(from).filter(|v| !known.contains(v)).collect();
        path.reverse();
        let depth = line(onto).count();
        let result = rebase_with(&self.0[from].version, &self.0[onto].version, rule);
        let (mut ours, mut holds) = (self.0[onto].content.clone(), known.clone());
        let mut expected = Vec::new();
        for &v in &path {
            let parent = self.0[v].parent.unwrap();
            let made_with = self.0[v]
                .merged
                .and_then(|merged| Some((merged, self.made_with(v)?)));
            let outcome = match made_with {
                Some((merged, made_with)) => {
                    let mut both = holds.clone();
                    both.extend(&self.0[parent].holds);
                    let rule = match made_with {
                        Nodes::Implied => Nodes::Implied,
                        Nodes::Explicit => rule,
                    };
                    self.merge(&ours, &both, merged, rule)
                }
                // The changes of a commit are those since its parent.
                None => self.merge(&ours, &self.0[parent].holds, v, rule),
            };
            if let Some(merged) = self.0[v].merged {
                holds.extend(&self.0[merged].holds);
            }
            let valid = is_valid(&outcome.content, self.is_multi());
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
    fn check(
        &self,
        (a, b): (usize, usize),
        ours: &Snapshot,
        theirs: &Snapshot,
        rule: Nodes,
        counts: &mut Counts,
    ) {
        let context = format!("merge of {b} into {a} with {rule:?}");
        let multi = ours.is_multigraph();
        let best = self.best(&self.0[a].holds, &self.0[b].holds);
        let outcome = self.merge(&self.0[a].content, &self.0[a].holds, b, rule);
        counts.merges += 1;
        counts.crossed += usize::from(best.len() > 1);
        let settled = !outcome.own_edges.is_empty();
        counts.settled += usize::from(settled);
        counts.settled_crossed += usize::from(settled && best.len() > 1);
        let d = merge_changes_with(ours, theirs, rule).unwrap();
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
        let applied = w.apply_diff_with(&d, rule);
        let applied = applied.map(|()| content(&w.commit("applied")));
        let merged = merge_with(ours, theirs, "merge", None, rule);
        assert_eq!(merged.as_ref().map(content).map_err(Clone::clone), applied);
        if rule == Nodes::Implied {
            self.check_order((a, b), ours, theirs, &merged);
        }
        let conflicts = match &merged {
            Ok(merged) => {
                assert_eq!(content(merged), outcome.content, "{context}");
                assert!(is_valid(&outcome.content, multi) && outcome.conflicts.is_empty());
                assert_eq!(diff(ours, merged).as_ref(), Ok(&d), "{context}");
                let nodes = outcome.content.keys().filter(|x| is_node(x));
                counts.implied += usize::from(!nodes.eq(&outcome.nodes));
                return;
            }
            Err(Error::MergeConflict(conflicts)) => conflicts,
            Err(e) => panic!("{context}: {e}"),
        };
        let mut found = BTreeSet::new();
        for c in conflicts {
            let base = match c {
                Conflict::Edge { base, .. } => base.map(weight),
                Conflict::Attribute { base, .. } => base.clone(),
                Conflict::MissingAttributeTarget { v: Some(_), .. }
                | Conflict::AttributesInUse { v: Some(_), .. } => continue,
                about_a_node => {
                    assert_eq!(rule, Nodes::Explicit, "{context}: {about_a_node}");
                    continue;
                }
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
        counts.conflicts += 1;
        counts.baseless += usize::from(baseless);
    }

    /// Where no node of the two versions stands alone, none does in the merge of `b` into `a` either,
    /// and it is that of `a` into `b`, if nodes follow from their edges.
    fn check_order(
        &self,
        (a, b): (usize, usize),
        ours: &Snapshot,
        theirs: &Snapshot,
        merged: &Result<Snapshot>,
    ) {
        let multi = self.is_multi();
        if [a, b]
            .iter()
            .any(|&v| !alone(&self.0[v].content, multi).is_empty())
        {
            return;
        }
        let other = merge_with(theirs, ours, "the other way round", None, Nodes::Implied);
        match (merged, other) {
            (Ok(one), Ok(other)) => {
                assert_eq!(content(one), content(&other), "{b} into {a}");
                assert_eq!(alone(&content(one), multi), BTreeSet::new());
            }
            (Err(Error::MergeConflict(one)), Err(Error::MergeConflict(other))) => {
                let elements = |list: &[Conflict]| -> BTreeSet<_> {
                    list.iter().filter_map(element).collect()
                };
                assert_eq!(elements(one), elements(&other));
            }
            (one, other) => panic!("{b} into {a}: {one:?}, {a} into {b}: {other:?}"),
        }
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

/// What [`merges_of`] has seen.
#[derive(Debug, Default)]
struct Counts {
    merges: usize,
    /// Those with several bases.
    crossed: usize,
    conflicts: usize,
    /// Conflicts about an element without a base.
    baseless: usize,
    /// Merges that take or keep a node, other than if each one is decided by itself.
    implied: usize,
    /// Merges in which that is so of a parallel edge, because annotations are elements; and those with
    /// several bases among them.
    settled: usize,
    settled_crossed: usize,
    /// Merges in the histories that have changed nodes themselves, and those that have changed parallel
    /// edges.
    own_nodes: usize,
    own_edges: usize,
    /// Merges in the histories that the library has made and that are not explained.
    unexplained: usize,
}

/// Checks merges with each of `rules` on random histories that were made with them, of graphs or of
/// triples with annotations.
fn merges_of(rules: &[Nodes], seeds: std::ops::Range<u64>, annotated: bool) -> Counts {
    let mut counts = Counts::default();
    for seed in seeds {
        let mut rng = Rng(462 + seed);
        let (multi, foreign) = (annotated || seed % 3 == 0, seed % 4 == 0);
        let steps = 8 + rng.below(14) as usize;
        // Where nodes may stand alone, they are entities of their own, too.
        let any = rules == [Nodes::Explicit] || seed % 5 == 0;
        let edits = match annotated {
            true => Edits::Annotations,
            false if any => Edits::Any,
            false => Edits::Edges,
        };
        let history = random_history(&mut rng, steps, multi, foreign, rules, edits);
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
                    let rule = any_rule(&mut rng, rules);
                    history.check((a, b), ours, theirs, rule, &mut counts);
                }
            }
        };
        let versions: Vec<Snapshot> = history.0.iter().map(|m| m.version.clone()).collect();
        check(&history, &versions, 2);
        let explained = |versions: &[Snapshot]| -> Vec<(bool, BTreeSet<Element>)> {
            let known = versions.iter().map(|v| {
                let links = [&v.meta().parent, &v.meta().merged];
                assert!(
                    links
                        .iter()
                        .all(|link| link.as_ref().is_none_or(|l| v.meta().is_later_than(l)))
                );
                let (delta, names) = (&v.meta().delta, v.names());
                let name = |h: Handle| names.get(h).to_string();
                let own = delta.own_nodes().iter().map(|&h| node(&name(h)));
                let edges = delta.own_edges().iter();
                let edges =
                    edges.map(|((u, v), k)| (name(*u), Some(name(*v)), Some(k.to_string())));
                (v.meta().explained, own.chain(edges).collect())
            });
            known.collect()
        };
        let expected = |history: &History| -> Vec<(bool, BTreeSet<Element>)> {
            let known = history.0.iter();
            known
                .map(|made| (made.explained, made.own.clone()))
                .collect()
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
        if seed % 8 == 0 {
            let server = RepositoryServer::start(repo, "127.0.0.1:0", None).unwrap();
            let remote = RemoteRepository::new(&server.url()).unwrap();
            let copy = Repository::clone_from(&remote, dir.0.join("copy")).unwrap();
            server.stop();
            check(&history, &load(&copy), 4);
        }

        if !foreign {
            let known = history
                .0
                .iter()
                .filter(|v| v.merged.is_some() && !v.explained);
            counts.unexplained += known.count();
        }
        for (count, of_nodes) in [
            (&mut counts.own_nodes, true),
            (&mut counts.own_edges, false),
        ] {
            let own = |v: &&Made| v.own.iter().any(|x| is_node(x) == of_nodes);
            *count += history.0.iter().filter(own).count();
        }
    }
    eprintln!("{counts:?}");
    counts
}

#[test]
fn merges_equal_their_definition() {
    let counts = merges_of(&[Nodes::Explicit], 0..cases(160), false);
    assert!(
        counts.crossed > 1000 && counts.conflicts > 1000 && counts.baseless > 10,
        "{counts:?}"
    );
    assert!(counts.unexplained * 100 < counts.merges, "{counts:?}");
    assert_eq!([counts.implied, counts.own_nodes, counts.own_edges], [0; 3]);
}

/// The same where nodes follow from their edges, in all merges or in some.
#[test]
fn merges_that_imply_their_nodes_equal_their_definition() {
    for (rules, seeds) in [
        (&[Nodes::Implied][..], 0..cases(160)),
        (&[Nodes::Explicit, Nodes::Implied], 1000..1000 + cases(160)),
    ] {
        let counts = merges_of(rules, seeds, false);
        assert!(
            counts.crossed > 1000 && counts.conflicts > 1000 && counts.baseless > 10,
            "{counts:?}"
        );
        assert!(counts.implied > 300 && counts.own_nodes > 15, "{counts:?}");
        assert!(counts.unexplained * 100 < counts.merges, "{counts:?}");
        assert_eq!(counts.own_edges, 0);
    }
}

/// The same for triples with annotations, each of which is an element, whether a version keeps it in
/// the parallel edge of its triple or in triples of a reifier.
#[test]
fn merges_of_annotated_triples_equal_their_definition() {
    let counts = merges_of(&[Nodes::Implied], 0..cases(60), true);
    assert!(
        counts.crossed > 300 && counts.conflicts > 100 && counts.settled > 100,
        "{counts:?}"
    );
    assert!(
        counts.settled_crossed > 10 && counts.own_edges > 5,
        "{counts:?}"
    );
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
/// `shared` other branches, which have a commit each, too. If nodes follow from their edges, each side
/// also takes one of the last two edges of the same node, and brings it back a round later: the merge
/// takes this node, which no commit does.
fn rounds(habit: Habit, shared: usize, n: i64, nodes: Nodes) -> [Snapshot; 2] {
    let commit = |on: &Snapshot, node: &str, i: i64| {
        let mut w = on.branch();
        w.set_node_attr(node, "k", i).unwrap();
        if nodes == Nodes::Implied && ["main", "dev"].contains(&node) {
            match w.has_node("shared") && w.has_edge("shared", node) {
                true => w.remove_edge("shared", node).unwrap(),
                false => {
                    let _ = w.add_node("shared");
                    w.add_edge("shared", node, 1).unwrap();
                }
            }
        }
        w.commit("commit")
    };
    let merge = |ours: &Snapshot, theirs: &Snapshot, message: &str| {
        merge_with(ours, theirs, message, None, nodes)
    };
    let mut g = Graph::directed();
    g.add_nodes(["main", "dev", "x", "y", "shared"]).unwrap();
    g.add_edges([("shared", "main", 1), ("shared", "dev", 1)])
        .unwrap();
    let root = g.commit("root");
    let (mut main, mut dev) = (root.clone(), root.clone());
    let mut others: Vec<_> = ["x", "y"].map(|node| (node, root.clone())).into();
    others.truncate(shared);
    for i in 1..=n {
        main = commit(&main, "main", i);
        dev = commit(&dev, "dev", i);
        let merged = merge(&main, &dev, "dev into main").unwrap();
        let gone = nodes == Nodes::Implied && i % 2 == 1;
        assert_eq!(merged.has_node("shared"), !gone);
        assert_eq!(merged.meta().delta.own_nodes().len(), usize::from(gone));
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
    let work = |[main, dev]: [Snapshot; 2], nodes| {
        taken();
        let merged = merge_with(&main, &dev, "merge", None, nodes).unwrap();
        let work = taken();
        let values = ["main", "dev"].map(|node| merged.node_attr(node, "k").unwrap());
        assert_eq!(values, [Some(Value::Int(-1)), Some(Value::Int(-1))]);
        work
    };
    let habits = [Habit::OneWay, Habit::InTurn, Habit::Crossed];
    let cases = habits.into_iter().flat_map(|h| [0, 1, 2].map(|n| (h, n)));
    let rules = [Nodes::Explicit, Nodes::Implied];
    for ((habit, shared), rule) in cases.flat_map(|c| rules.map(|rule| (c, rule))) {
        let case = format!("{habit:?}, {shared} other branches, {rule:?}");
        let [few, many] = [40, 400].map(|n| work(rounds(habit, shared, n, rule), rule));
        assert!(few == many && few < 200, "{case}: {few}, {many}");
        // The same from a repository, whichever branch is loaded first. The merges are made again
        // there, which takes the same work for each.
        let loads = [15, 30].map(|n| {
            let dir = TempDir::new();
            let repo = Repository::init(dir.0.join("repo")).unwrap();
            let ids = rounds(habit, shared, n, rule).map(|v| repo.store(&v).unwrap());
            [0, 1].map(|first| {
                let repo = Repository::open(repo.path()).unwrap();
                taken();
                repo.load(ids[first]).unwrap();
                let loaded = ids.map(|id| repo.load(id).unwrap());
                let load = taken();
                let after = work(loaded, rule);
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

/// The same for a node, which `main` adds or takes in every round, and `dev` does so and back. If it
/// follows from its edges, another one in each round, its base does not matter, and the merge says that
/// it has decided about the node itself. Alone, it is an element like any other.
#[test]
fn a_node_with_edges_needs_no_base_if_it_follows_from_them() {
    let toggle = |on: &Snapshot, edge: Option<&str>| {
        let mut w = on.branch();
        if w.has_node("x") {
            w.remove_node("x").unwrap();
        } else {
            w.add_node("x").unwrap();
            edge.map_or(Ok(()), |to| w.add_edge("x", to, 1)).unwrap();
        }
        w.commit("commit")
    };
    let ids: Vec<String> = (0..2 * super::MAX_PAIRS).map(|i| format!("n{i}")).collect();
    // The first round after which both merges know such a node, or one that fails, with its errors.
    let play = |nodes: Nodes, alone: bool| {
        let mut own = None;
        let mut g = Graph::directed();
        g.add_nodes(ids.iter()).unwrap();
        // These stay, whatever is linked to them.
        g.set_node_attrs(ids.iter().map(|id| (id, "k", Value::Int(1))))
            .unwrap();
        let root = g.commit("root");
        let (mut main, mut dev) = (root.clone(), root);
        for (round, id) in ids.iter().enumerate() {
            let last = round.checked_sub(1).map(|n| ids[n].as_str());
            main = toggle(&main, (!alone).then_some(id));
            dev = toggle(&dev, None);
            dev = toggle(&dev, last.filter(|_| !alone));
            let merged = [(&main, &dev), (&dev, &main)]
                .map(|(ours, theirs)| merge_with(ours, theirs, "", None, nodes));
            let [Ok(ours), Ok(theirs)] = merged else {
                return (own, Some((round, merged.map(|m| m.unwrap_err()))));
            };
            let made = [&ours, &theirs];
            assert!(made.iter().all(|m| content(m) == content(&main)));
            let known = made.map(|m| m.meta().delta.own_nodes().len());
            assert!(own.is_some() || known[0] == known[1], "{round}: {known:?}");
            own = own.or((known == [1, 1]).then_some(round));
            (main, dev) = (ours, theirs);
        }
        (own, None)
    };
    let (own, error) = play(Nodes::Implied, false);
    assert_eq!(error, None);
    for (nodes, alone) in [(Nodes::Explicit, false), (Nodes::Implied, true)] {
        let (none, error) = play(nodes, alone);
        let (round, errors) = error.unwrap();
        assert!(round >= super::MAX_PAIRS - 1, "{round}");
        assert_eq!((none, own), (None, Some(round)));
        for error in errors {
            let expected = "node \"x\" has changed on both sides";
            assert!(
                matches!(&error, Error::LimitExceeded(m) if m.starts_with(expected)),
                "{error}"
            );
        }
    }
}

/// The nodes at both ends of an edge that goes are not searched for other edges.
#[test]
fn a_change_takes_the_same_work_at_a_hub() {
    /// Every step of a loop polls.
    fn polls(f: impl Fn()) -> usize {
        let stopped = |n: &usize| crate::cancel::run_until(*n, &f).is_some();
        (0..).find(stopped).unwrap()
    }
    let steps = [100, 10_000].map(|n| {
        let mut g = Graph::directed();
        let ids: Vec<String> = (0..n).map(|i| format!("n{i:05}")).collect();
        g.add_nodes(ids.iter().map(String::as_str).chain(["hub"]))
            .unwrap();
        g.add_edges(ids.iter().map(|id| ("hub", id.as_str(), 1)))
            .unwrap();
        let base = g.commit("base");
        let without = |id: &str| {
            let mut w = base.branch();
            w.remove_node(id).unwrap();
            w.commit(id)
        };
        let [a, b] = ["n00003", "n00005"].map(without);
        polls(|| {
            let merged = merge_with(&a, &b, "", None, Nodes::Implied).unwrap();
            assert_eq!(merged.node_count(), n - 1); // the hub, and all but two of its neighbors
        })
    });
    assert_eq!(steps[0], steps[1]);
}

/// A merge that is not explained has nothing that says how its nodes came about. When it is made again,
/// the rule is the one that gives the same, and the ordinary one if both do.
#[test]
fn a_merge_that_is_not_explained_is_made_again_with_the_rule_that_gives_the_same() {
    /// A commit that gives `on` these edges (`a>b`) and their ends, and says that it merges `theirs`.
    fn commit(on: &Snapshot, edges: &str, theirs: Option<&Snapshot>) -> Snapshot {
        let mut w = on.branch();
        w.remove_nodes(on.nodes()).unwrap();
        for (u, v) in edges.split(' ').map(|edge| edge.split_once('>').unwrap()) {
            let new = [u, v].into_iter().filter(|n| !w.has_node(n));
            w.add_nodes(new.collect::<Vec<_>>()).unwrap();
            w.add_edge(u, v, 1).unwrap();
        }
        w.merging = theirs.map(Merging::unexplained);
        w.commit(edges)
    }
    let base = commit(&Graph::directed().commit("empty"), "a>b a>x b>x", None);
    let check =
        |ours: &str, theirs: &str, merged: &str, onto: &str, expected: [(&str, &str); 2]| {
            let [ours, theirs, onto] = [ours, theirs, onto].map(|edges| commit(&base, edges, None));
            let merged = commit(&ours, merged, Some(&theirs));
            assert!(!merged.meta().explained);
            for (nodes, (edges, alone)) in
                [Nodes::Explicit, Nodes::Implied].into_iter().zip(expected)
            {
                let moved = rebase_with(&merged, &onto, nodes).unwrap();
                let mut expected = commit(&base, edges, None).branch();
                expected.add_nodes(alone.split_terminator(' ')).unwrap();
                assert_eq!(content(&moved), content(&expected.commit("")), "{nodes:?}");
            }
        };
    // Each side has taken another one of the last two edges of x, and so the merge has taken x. That does
    // not come out if x is an entity of its own. On another version x has a third edge, and stays.
    let both = [("a>b x>y", ""); 2];
    check("a>b b>x", "a>b a>x", "a>b", "a>b a>x b>x x>y", both);
    // Here x keeps an edge, whatever the rule. Where it has lost that one, it depends on the rule.
    let either = [("a>b b>c", "x"), ("a>b b>c", "")];
    check(
        "a>b a>x b>x b>c",
        "a>b a>x",
        "a>b a>x b>c",
        "a>b b>x",
        either,
    );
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
    w.merging = Some(Merging::unexplained(&theirs));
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
