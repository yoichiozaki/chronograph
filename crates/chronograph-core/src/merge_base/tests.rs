//! Merges against their definition, on random histories; and the work that they take.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::graph::{Merging, work};
use crate::symbols::Handle;
use crate::tests::ONE_IN;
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

/// The seeds of a random test. In a campaign, that is `CHRONOGRAPH_PROPTEST_CASES` of them, beginning
/// with `CHRONOGRAPH_PROPTEST_SEED`.
fn seeds(default: u64) -> std::ops::Range<u64> {
    let given = |name| std::env::var(name).ok()?.parse().ok();
    let first = given("CHRONOGRAPH_PROPTEST_SEED").unwrap_or(0);
    let count = given("CHRONOGRAPH_PROPTEST_CASES").unwrap_or(default / ONE_IN as u64);
    first..first + count
}

/// Whether there are more than so many, or the share of [`ONE_IN`].
fn more<const N: usize>(counts: [(usize, usize); N]) -> bool {
    counts.iter().all(|&(n, least)| n > least / ONE_IN)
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
    /// What it says about triples.
    facts: BTreeMap<Triple, Fact>,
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
    /// Whether it starts from a value of the parallel edge of a triple that none of the common versions
    /// has.
    derived: bool,
    /// Whether the values alone would tell something else about a triple than the commits.
    by_commits: bool,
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

/// The same, wherever the version keeps the annotations.
#[derive(Clone, Debug, Default, PartialEq)]
struct Fact {
    asserted: bool,
    notes: BTreeSet<Note>,
}

impl Fact {
    /// What the parallel edge of the triple holds: nothing, or the only annotation if there is one.
    fn edge(&self) -> Option<Option<&Note>> {
        let only = self.notes.first().filter(|_| self.notes.len() == 1);
        self.asserted.then_some(only)
    }

    /// Whether the parallel edge tells everything.
    fn is_simple(&self) -> bool {
        self.notes.len() <= usize::from(self.asserted)
    }

    /// Only whether it asserts the triple.
    fn assertion(&self) -> Fact {
        let (asserted, notes) = (self.asserted, BTreeSet::new());
        Fact { asserted, notes }
    }

    /// Only the annotations that say this.
    fn only(&self, says: &str) -> Fact {
        let notes = self.notes.iter().filter(|(other, _)| other == says);
        let (asserted, notes) = (false, notes.cloned().collect());
        Fact { asserted, notes }
    }

    /// Whether it asserts the triple, or has an annotation.
    fn has(&self, what: Option<&Note>) -> bool {
        what.map_or(self.asserted, |n| self.notes.contains(n))
    }

    /// The same with the numbers that loading gives to annotations that are equal.
    fn loaded(&self) -> Fact {
        let mut notes: BTreeSet<Note> = BTreeSet::new();
        for (says, _) in &self.notes {
            let copy = notes.iter().filter(|(other, _)| other == says).count();
            notes.insert((says.clone(), copy));
        }
        let asserted = self.asserted;
        Fact { asserted, notes }
    }
}

/// What a merge starts from: what the common version says about a triple, or a merge of the common
/// versions, and whether they are in conflict about it.
type Base = (Fact, bool);

/// What two versions that start from `base` give together, element by element, and whether they are in
/// conflict about the parallel edge of the triple.
fn together((base, disputed): &Base, ours: &Fact, theirs: &Fact) -> (Fact, bool) {
    let [now, old, new] = [ours, base, theirs].map(Fact::edge);
    let asserted = ours.asserted && base.asserted && theirs.asserted;
    let keeps_one = |side: &Fact| !side.notes.is_disjoint(&base.notes);
    let others = asserted && (keeps_one(ours) || keeps_one(theirs));
    let conflict = now != new && (*disputed || (now != old && new != old && !others));
    let same = ours.asserted == base.asserted;
    let both = Fact {
        asserted: if same { theirs } else { ours }.asserted,
        notes: &(&ours.notes - &(&base.notes - &theirs.notes)) | &(&theirs.notes - &base.notes),
    };
    (both, conflict)
}

impl Said {
    fn fact(&self) -> Fact {
        Fact {
            asserted: self.record.is_some(),
            notes: self.notes.keys().cloned().collect(),
        }
    }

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

/// Whether every triple is in the form that loading gives it.
fn is_loaded(content: &Content) -> bool {
    statements(content).iter().all(|(t, said)| {
        let (u, v, key) = t.clone();
        let record = said.record.iter().cloned();
        let record = record.map(|value| ((u.clone(), Some(v.clone()), Some(key.clone())), value));
        let notes = said.notes.values().flatten();
        let edges = record.chain(notes.map(|(x, y)| (x.clone(), y.clone())));
        edges.collect::<Content>() == as_loaded(t, &said.fact().loaded())
    })
}

/// The parallel edges with which a loaded document says this about a triple.
fn as_loaded((s, o, key): &Triple, Fact { asserted, notes }: &Fact) -> Content {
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
    if *asserted {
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
        self.add(content(&version), version, parent, merged);
    }

    fn add(
        &mut self,
        content: Content,
        version: Snapshot,
        parent: Option<usize>,
        merged: Option<usize>,
    ) {
        let mut holds = BTreeSet::from([self.0.len()]);
        for link in [parent, merged].into_iter().flatten() {
            holds.extend(&self.0[link].holds);
        }
        let facts = statements(&content).into_iter();
        self.0.push(Made {
            facts: facts.map(|(t, said)| (t, said.fact())).collect(),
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
        let mut unsaid = p.facts.keys().chain(q.facts.keys()).filter(|t| {
            p.facts.get(t) != q.facts.get(t)
                && !self.has_said(&p.holds, &q.holds, t, &Fact::clone)
                && !self.has_said(&q.holds, &p.holds, t, &Fact::clone)
        });
        let made = self.made_with(v).map(|rule| self.again(v, rule));
        match made {
            Some(made) if without_author.next().is_none() && unsaid.next().is_none() => {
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

    fn fact(&self, v: usize, t: &Triple) -> Fact {
        self.0[v].facts.get(t).cloned().unwrap_or_default()
    }

    /// The same for what is said about a triple, or for a `part` of that. No merge has changed it itself
    /// unless it is not explained.
    fn has_said(
        &self,
        holds: &BTreeSet<usize>,
        others: &BTreeSet<usize>,
        t: &Triple,
        part: &dyn Fn(&Fact) -> Fact,
    ) -> bool {
        holds.difference(others).any(|&v| {
            let made = &self.0[v];
            let before = made.parent.map_or(Fact::default(), |p| self.fact(p, t));
            match made.merged {
                Some(_) => !made.explained,
                None => part(&self.fact(v, t)) != part(&before),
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

    /// What the merges say about a triple that have been made of exactly the versions `best`, among those
    /// in `holds` and not in `common`, if there are any and they say the same.
    fn made(
        &self,
        best: &[usize],
        holds: &BTreeSet<usize>,
        common: &BTreeSet<usize>,
        t: &Triple,
    ) -> Option<Fact> {
        let made = holds.difference(common).filter(|&&v| {
            let links = [self.0[v].parent, self.0[v].merged];
            let links = links.into_iter().flatten().collect::<BTreeSet<usize>>();
            let is_of_these = links == best.iter().copied().collect();
            self.0[v].merged.is_some() && self.0[v].explained && is_of_these
        });
        let mut facts: Vec<Fact> = made.map(|&v| self.fact(v, t)).collect();
        facts.dedup();
        facts.pop().filter(|_| facts.is_empty())
    }

    /// What a merge starts from in a triple, of version `b` and one that contains `holds` and says
    /// something else, `ours`. If there are several common versions, the commits tell who has changed
    /// it: if only one of the two has, it is what the other one says. If both have, that is so for every
    /// single annotation that only one has changed, and for whether the triple is asserted. But if the
    /// parallel edge tells everything on both sides, it is one thing, like any other edge.
    ///
    /// Otherwise it is what a merge of the common versions says. If one of the two has begun at one, it
    /// is that one, whatever rule it was made with.
    fn start(&self, ours: &Fact, holds: &BTreeSet<usize>, b: usize, t: &Triple) -> Base {
        let (theirs, others) = (self.fact(b, t), &self.0[b].holds);
        let best = self.best(holds, others);
        let unchanged = |part: &dyn Fn(&Fact) -> Fact| {
            let by = [(holds, others), (others, holds)];
            match by.map(|(one, other)| self.has_said(one, other, t, part)) {
                [true, false] if best.len() > 1 => Some(&theirs),
                [false, true] if best.len() > 1 => Some(ours),
                _ => None,
            }
        };
        if let Some(base) = unchanged(&Fact::clone) {
            return (base.clone(), false);
        }
        let made = self.made(&best, &(holds | others), &(holds & others), t);
        let made = made.map(|fact| (fact, false));
        let (mut base, disputed) = made.unwrap_or_else(|| self.base_fact(&best, t));
        if ours.is_simple() && theirs.is_simple() {
            return (base, disputed);
        }
        if ours.asserted != theirs.asserted
            && let Some(other) = unchanged(&Fact::assertion)
        {
            base.asserted = other.asserted;
        }
        let differ = &ours.notes ^ &theirs.notes;
        for says in differ.iter().map(|(says, _)| says) {
            if let Some(other) = unchanged(&|fact| fact.only(says)) {
                base.notes.retain(|(other, _)| other != says);
                base.notes.extend(other.only(says).notes);
            }
        }
        (base, disputed)
    }

    /// What a merge of `versions` says about a triple. It is one thing for the whole triple: the value of
    /// its parallel edge follows from it, as loading would have it, and is no element of its own.
    fn base_fact(&self, versions: &[usize], t: &Triple) -> Base {
        let facts: Vec<Fact> = versions.iter().map(|&v| self.fact(v, t)).collect();
        let n = facts.len();
        if n == 1 {
            return (facts[0].clone(), false);
        }
        // What any two of them start from.
        let mut bases = BTreeMap::new();
        for (i, j) in (0..n).flat_map(|j| (0..j).map(move |i| (i, j))) {
            if facts[i] != facts[j] {
                let holds = &self.0[versions[i]].holds;
                bases.insert((i, j), self.start(&facts[i], holds, versions[j], t));
            }
        }
        if n == 2 {
            return bases
                .get(&(0, 1))
                .map_or((facts[0].clone(), false), |base| {
                    let (both, conflict) = together(base, &facts[0], &facts[1]);
                    (both.loaded(), conflict)
                });
        }
        // Of two that differ in something, the one that still has what both start from is out of date.
        let base = |i: usize, j: usize| &bases[&(i.min(j), i.max(j))];
        let conflict = |i: usize, j: usize| together(base(i, j), &facts[i], &facts[j]).1;
        let edges_differ = |i: usize, j: usize| facts[i].edge() != facts[j].edge();
        let current = (0..n).filter(|&i| {
            !(0..n).any(|j| {
                let old = || base(i, j).0.edge() == facts[i].edge();
                edges_differ(i, j) && !conflict(i, j) && old()
            })
        });
        let current: Vec<usize> = current.collect();
        let mut pairs = current
            .iter()
            .flat_map(|&i| current.iter().map(move |&j| (i, j)));
        let disputed =
            current.is_empty() || pairs.any(|(i, j)| edges_differ(i, j) && conflict(i, j));
        let all = facts.iter().chain(bases.values().map(|(base, _)| base));
        if !disputed && all.clone().all(Fact::is_simple) {
            return (facts[current[0]].clone(), false);
        }
        let merged = |what: Option<&Note>| {
            let current = (0..n).filter(|&i| {
                !(0..n).any(|j| {
                    let [mine, other] = [i, j].map(|i| facts[i].has(what));
                    mine != other && base(i, j).0.has(what) == mine
                })
            });
            // Where nobody knows, it is there.
            let values: BTreeSet<bool> = current.map(|i| facts[i].has(what)).collect();
            values != BTreeSet::from([false])
        };
        let notes = facts.iter().flat_map(|fact| &fact.notes);
        let merged = Fact {
            asserted: merged(None),
            notes: notes.filter(|n| merged(Some(n))).cloned().collect(),
        };
        (merged.loaded(), disputed)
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
            derived: false,
            by_commits: false,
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

    /// Decides again about the triples that the two sides say something about, with every annotation as an
    /// element, and puts what comes out into the form that loading gives it ([`together`]).
    fn settle_annotations(
        &self,
        ours: &Content,
        holds: &BTreeSet<usize>,
        b: usize,
        out: &mut Outcome,
    ) {
        let [mine, other] = [ours, &self.0[b].content].map(statements);
        let triples: BTreeSet<&Triple> = mine.keys().chain(other.keys()).collect();
        let best = self.best(holds, &self.0[b].holds);
        for t in triples {
            let nothing = Said::default();
            let [now, after] = [&mine, &other].map(|all| all.get(t).unwrap_or(&nothing));
            if now == after {
                continue;
            }
            let base = self.start(&now.fact(), holds, b, t);
            let (result, conflict) = together(&base, &now.fact(), &after.fact());
            let by_values = together(&self.base_fact(&best, t), &now.fact(), &after.fact());
            out.by_commits |= by_values != (result.clone(), conflict);
            let (base, disputed) = base;
            let record: Element = (t.0.clone(), Some(t.1.clone()), Some(t.2.clone()));
            let base_record = as_loaded(t, &base).remove(&record);
            let has_it = |v: &usize| self.value(*v, &record) == base_record;
            out.derived |= !disputed && now.record != after.record && !best.iter().any(has_it);

            // The parallel edges of the triple and of its reifiers.
            let edges = |said: &Said| -> Content {
                let record = said.record.iter().map(|value| (&record, value));
                let edges = record.chain(said.notes.values().flatten());
                edges.map(|(x, y)| (x.clone(), y.clone())).collect()
            };
            let (before, theirs) = (edges(now), edges(after));
            let single: Content = {
                let known: BTreeSet<&Element> = before.keys().chain(theirs.keys()).collect();
                let own = out.content.iter().filter(|(x, _)| known.contains(x));
                own.map(|(x, y)| (x.clone(), y.clone())).collect()
            };
            let then = if conflict {
                // The record stays as it is, and with it the annotation in it. Those in triples come
                // and go, unless they are in the record of the common version or of the other side.
                let mut then = before.clone();
                let in_base = base.edge().flatten().filter(|_| !disputed);
                for (n, edges) in &now.notes {
                    if !result.notes.contains(n) && in_base != Some(n) {
                        then.retain(|x, _| !edges.contains_key(x));
                    }
                }
                for (n, edges) in &after.notes {
                    if !now.notes.contains_key(n) && result.notes.contains(n) {
                        then.extend(edges.clone());
                    }
                }
                then
            } else {
                as_loaded(t, &result.loaded())
            };

            let was_conflict = out.conflicts.remove(&record);
            if !conflict {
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
            if conflict {
                let base = (!disputed).then_some(base_record);
                out.changed
                    .insert(record.clone(), (base, after.record.clone()));
                out.conflicts.insert(record);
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

/// One of the smallest updates of the only triple of `g`, about which `said` is known: an annotation
/// comes or goes, or the triple or a second annotation does if there are 3 or 4 `kinds`. Now and then
/// an annotation comes once more.
fn edit_statement(rng: &mut Rng, g: &mut Graph, said: &Fact, kinds: u64) {
    let triple = "<urn:s> <urn:p> \"o\"";
    let note = |says: &str| {
        let reifies = format!("<{}> <<( {triple} )>>", rdf::RDF_REIFIES);
        format!("{reifies} ; <urn:note> \"{says}\"")
    };
    let says = match rng.below(kinds) {
        0 | 1 => Some("a"),
        2 => None,
        _ => Some("b"),
    };
    let text = match says {
        None if said.asserted => format!("DELETE DATA {{ {triple} }}"),
        None => format!("INSERT DATA {{ {triple} }}"),
        Some(says) => {
            let is_there = said
                .notes
                .iter()
                .any(|(note, _)| note.ends_with(&format!("\"{says}\"")));
            if is_there && rng.below(8) > 0 {
                let all = format!("{{ ?r {} . ?r ?p ?o }}", note(says));
                format!("DELETE {all} WHERE {all}")
            } else {
                format!("INSERT DATA {{ [] {} }}", note(says))
            }
        }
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
/// if `foreign`, merges in which one side wins every conflict, and others that keep anything of their two
/// sides. All but the last use one of `rules`.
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
            6 => drop(history.rebase(from, other, rule)),
            // Two versions merge each other.
            8..10 => {
                history.meet(from, other, rule);
                history.meet(other, from, rule);
            }
            7 if foreign => {
                let edits = rng.below(3);
                history.meet_somehow(from, other, |w| (0..edits).for_each(|_| edit(rng, w)));
            }
            10 if foreign => {
                let wins = [Resolution::Ours, Resolution::Theirs][rng.below(2) as usize].clone();
                let options = MergeOptions::from(rule).with_resolution(wins);
                let settled = merge_with(&ours, &theirs, "settled", None, options).unwrap();
                history.push(settled, Some(from), Some(other));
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

/// A history about one triple. For some rounds, two sides merge the same branches, each one in an order
/// of its own, and go on from there with a few updates. Then both are merged, and that is rebased. If
/// `foreign`, some merges are none of this library. The other result is how many merges with several
/// bases have been made again.
fn crossed_history(rng: &mut Rng, foreign: bool) -> (History, usize) {
    fn commit(rng: &mut Rng, history: &mut History, on: usize, updates: u64, kinds: u64) -> usize {
        (0..updates).fold(on, |on, _| {
            let made = &history.0[on];
            let said = made.facts.values().next().cloned().unwrap_or_default();
            let mut w = made.version.branch();
            edit_statement(rng, &mut w, &said, kinds);
            // Two versions with the same parent and content are not one commit with that.
            let message = format!("version {}", history.0.len());
            history.push(w.commit(&message), Some(on), None);
            history.0.len() - 1
        })
    }
    fn take(rng: &mut Rng, from: &mut Vec<usize>) -> usize {
        from.swap_remove(rng.below(from.len() as u64) as usize)
    }
    let kinds = [2, 2, 3, 4][rng.below(4) as usize];
    let mut history = History::default();
    history.push(Graph::new_multi(true).commit("root"), None, None);
    let updates = rng.below(4);
    let mut sides = [commit(rng, &mut history, 0, updates, 4); 2];
    for _ in 0..1 + rng.below(3) {
        // A branch, one that goes on from it, which can undo what it has done, and an independent one that
        // can do the same. Sometimes one is missing.
        let mut branches: Vec<usize> = Vec::new();
        for goes_on in [false, true, false] {
            if branches.len() == 1 && rng.below(4) == 0 {
                continue;
            }
            let on = match branches.last() {
                Some(&last) if goes_on => last,
                _ => sides[rng.below(2) as usize],
            };
            let updates = [1, 1, 1, 2][rng.below(4) as usize];
            branches.push(commit(rng, &mut history, on, updates, kinds));
        }
        for side in &mut sides {
            let mut left = branches.clone();
            *side = take(rng, &mut left);
            while !left.is_empty() {
                let mut both = vec![*side, take(rng, &mut left)];
                let (a, b) = (take(rng, &mut both), both[0]);
                let merged = if foreign && rng.below(8) == 0 {
                    let edits = rng.below(2);
                    let edit = |w: &mut Graph| {
                        (0..edits).for_each(|_| edit_statement(rng, w, &Fact::default(), kinds))
                    };
                    history.meet_somehow(a, b, edit)
                } else {
                    history.meet(a, b, Nodes::Implied)
                };
                *side = merged.unwrap_or(*side);
            }
            let updates = [0, 0, 1, 2, 2, 3][rng.below(6) as usize];
            *side = commit(rng, &mut history, *side, updates, kinds);
        }
    }
    let mut again = 0;
    if let Some(from) = history.meet(sides[0], sides[1], Nodes::Implied) {
        let (old, updates) = (rng.below(history.0.len() as u64) as usize, rng.below(3));
        let onto = commit(rng, &mut history, old, updates, kinds);
        again = history.rebase(from, onto, Nodes::Implied);
    }
    (history, again)
}

impl History {
    /// What a merge of several versions says does not depend on whether somebody has made it: the ones of
    /// exactly the versions `best` that `a` or `b` contains say it, too, if their nodes are implied. (One can come
    /// out like that by the other rule only, while this one has a conflict and keeps the same.)
    fn check_base(&self, best: &[usize], a: usize, b: usize) {
        let common: BTreeSet<usize> = &self.0[a].holds & &self.0[b].holds;
        for m in self.0[a].holds.union(&self.0[b].holds).copied() {
            let made = &self.0[m];
            let is_theirs = &common | &BTreeSet::from([m]) == made.holds && !common.contains(&m);
            if made.merged.is_none() || !is_theirs || !made.explained {
                continue;
            }
            let known = best.iter().flat_map(|&v| self.0[v].facts.keys());
            for t in made.facts.keys().chain(known) {
                if self.base_fact(best, t) != (self.fact(m, t), false) {
                    let implied = self.again(m, Nodes::Implied);
                    let is_implied =
                        implied.conflicts.is_empty() && implied.content == made.content;
                    assert!(!is_implied, "{best:?} in {m}: {t:?}");
                }
            }
        }
    }

    /// A merge of version `b` into version `a` that something else has made: it keeps what is in `a`, and
    /// what `edit` makes of that. Returns it, unless it is the one that this library makes.
    fn meet_somehow(&mut self, a: usize, b: usize, edit: impl FnOnce(&mut Graph)) -> Option<usize> {
        let mut w = self.0[a].version.branch();
        edit(&mut w);
        w.merging = Some(Merging::unexplained(&self.0[b].version));
        self.push(w.commit("foreign"), Some(a), Some(b));
        if self.0.last()?.explained {
            self.0.pop();
            return None;
        }
        Some(self.0.len() - 1)
    }

    /// Merges version `b` into version `a`, which takes over the values of `b` first where the two
    /// conflict. Returns the merge.
    fn meet(&mut self, mut a: usize, b: usize, rule: Nodes) -> Option<usize> {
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
            w.apply_diff_with(&d, rule).ok()?;
            ours = w.commit("take theirs");
            self.push(ours.clone(), Some(a), None);
            a = self.0.len() - 1;
        }
        let merged = merge_with(&ours, &theirs, "meet", None, rule).ok()?;
        self.push(merged, Some(a), Some(b));
        Some(self.0.len() - 1)
    }

    /// How often versions have merged each other before `a` and `b`, neither with the other one's merge:
    /// 0 if the two have one common version that contains all others.
    fn rounds(&self, a: usize, b: usize) -> usize {
        let best = self.best(&self.0[a].holds, &self.0[b].holds);
        let pairs = best.iter().enumerate();
        let pairs = pairs.flat_map(|(i, &a)| best[..i].iter().map(move |&b| (a, b)));
        pairs.map(|(a, b)| 1 + self.rounds(a, b)).max().unwrap_or(0)
    }

    /// Rebases version `from` onto version `onto`, and checks that against its definition: what
    /// `onto` does not contain is made again, a commit with its own changes, and a merge as one
    /// that knows of the merged version what the new and the old parent know. Nodes follow from their
    /// edges in a merge that was made like that, too, whatever `rule` says. A merge that something else has
    /// made has decided about conflicts, also of the commits before it ([`History::check_made_again`]). So has
    /// one that comes out without a conflict only by the other rule.
    /// Returns how many merges with several bases have been made again.
    fn rebase(&mut self, from: usize, onto: usize, rule: Nodes) -> usize {
        let line = |v: usize| std::iter::successors(Some(v), |&v| self.0[v].parent);
        let known = &self.0[onto].holds;
        let mut path: Vec<usize> = line(from).filter(|v| !known.contains(v)).collect();
        path.reverse();
        let depth = line(onto).count();
        let result = rebase_with(&self.0[from].version, &self.0[onto].version, rule);
        let (first, mut tip, mut crossed) = (self.0.len(), onto, 0);
        // (If nodes are entities of their own now, one that has made them follow from their edges has, too.)
        let is_plain = |made: Nodes| made == Nodes::Explicit || made == rule;
        let decides = path
            .iter()
            .map(|&v| self.0[v].merged.is_some() && !self.made_with(v).is_some_and(is_plain));
        let decides: Vec<bool> = decides.collect();
        let last_decision = decides.iter().rposition(|decides| *decides);
        let is_disputed = |history: &History, v: usize| {
            let then = history.again(v, rule);
            !then.conflicts.is_empty() || !is_valid(&then.content, history.is_multi())
        };
        for (i, &v) in path.iter().enumerate() {
            let (made, ours) = (&self.0[v], &self.0[tip]);
            let old = &self.0[made.parent.unwrap()];
            // What a merge knows on its first side, without the copies of what the other side contains.
            let known = |merged: usize| {
                let copies = (0..i).filter(|&j| self.0[merged].holds.contains(&path[j]));
                let copies: BTreeSet<usize> = copies.map(|j| first + j).collect();
                &(&ours.holds | &old.holds) - &copies
            };
            let made_with = made.merged.and_then(|_| self.made_with(v));
            let rule = made_with.filter(|&made| !is_plain(made)).unwrap_or(rule);
            let outcome = match made.merged {
                Some(merged) => {
                    let known = known(merged);
                    let best = self.best(&known, &self.0[merged].holds);
                    crossed += usize::from(made_with.is_some() && best.len() > 1);
                    self.merge(&ours.content, &known, merged, rule)
                }
                // The changes of a commit are those since its parent.
                None => self.merge(&ours.content, &old.holds, v, rule),
            };
            let valid = is_valid(&outcome.content, self.is_multi());
            // One that only the other rule makes without a conflict can have been settled like that.
            let is_foreign = decides[i] && (made_with.is_none() || is_disputed(self, v));
            let is_open = is_foreign || !outcome.conflicts.is_empty() || !valid;
            if is_open && last_decision.is_some_and(|last| i <= last) {
                // Without the version there is nothing to go on from.
                let Ok(rebased) = &result else {
                    self.0.truncate(first);
                    return 0;
                };
                let (id, ..) = rebased.timeline()[depth + i];
                let version = rebased.ancestor(id).unwrap();
                if is_foreign {
                    let base = self.0[path[0]].parent.unwrap();
                    self.check_made_again(v, [tip, base, onto], &outcome, &version, rule);
                }
                let merged = made.merged;
                self.add(content(&version), version, Some(tip), merged);
                tip = self.0.len() - 1;
                continue;
            }
            if !outcome.conflicts.is_empty() || !valid {
                let id = made.version.version_id().to_string();
                let error = result.unwrap_err();
                assert!(matches!(&error, Error::ReplayConflict { version, .. } if *version == id));
                self.0.truncate(first);
                return 0;
            }
            // The next ones build on it. Its version comes below.
            let (version, merged) = (ours.version.clone(), made.merged);
            self.add(outcome.content, version, Some(tip), merged);
            tip = self.0.len() - 1;
        }
        let rebased = result.unwrap();
        let new = rebased.timeline().split_off(depth);
        assert_eq!(new.len(), path.len());
        for ((id, ..), made) in new.iter().zip(&mut self.0[first..]) {
            made.version = rebased.ancestor(*id).unwrap();
            assert_eq!(content(&made.version), made.content);
        }
        crossed
    }

    /// Checks what has become of merge `v`, which something else has made, on version `tip`: what both sides
    /// have as they had it comes out as it did, and everything else as in a merge, `natural`. One side is
    /// `tip`. The other one is what the merge brings of the version merged, or what the new base has of it, as
    /// the old one had.
    fn check_made_again(
        &self,
        v: usize,
        [tip, base, onto]: [usize; 3],
        natural: &Outcome,
        moved: &Snapshot,
        rule: Nodes,
    ) {
        let made = &self.0[v];
        let [old, merged] = [made.parent, made.merged].map(|link| &self.0[link.unwrap()]);
        let [before, other] = [base, onto].map(|v| {
            let first = crate::MergeOptions::from(rule).with_resolution(crate::Resolution::Ours);
            content(&merge_with(&self.0[v].version, &merged.version, "", None, first).unwrap())
        });
        let moved = content(moved);
        let facts = |content: &Content| -> BTreeMap<Triple, Fact> {
            let said = statements(content).into_iter();
            said.map(|(t, said)| (t, said.fact())).collect()
        };
        let known = [&before, &other, &moved].map(facts);
        let of_natural = facts(&natural.content);
        let all = [&old.facts, &merged.facts, &made.facts, &self.0[tip].facts];
        let triples = all.into_iter().chain(&known).flat_map(|facts| facts.keys());
        let triples: BTreeSet<&Triple> = triples.collect();
        let then = self.again(v, rule);
        let of_then = facts(&then.content);
        for t in &triples {
            let fact = |facts: &BTreeMap<Triple, Fact>| facts.get(*t).cloned().unwrap_or_default();
            let [o, theirs, m, x] = all.map(fact);
            let [b, s, r] = known.each_ref().map(fact);
            let [n, p] = [&of_natural, &of_then].map(fact);
            let (u, w, key) = (*t).clone();
            let record = (u, Some(w), Some(key));
            let of_reifiers = natural.changed.keys().any(|(u, ..)| u.starts_with("_:"));
            // One about which there was a conflict, or that the parallel edge says on both sides, is one thing. The
            // others have parts.
            let is_one = then.conflicts.contains(&record)
                || [&o, &theirs, &m].iter().all(|fact| fact.is_simple());
            let is_all = natural.changed.contains_key(&record) && (n == theirs || n == p);
            let says = [&o, &theirs, &m, &x, &b, &s, &r, &n];
            let says = says.iter().flat_map(|fact| &fact.notes);
            let says: BTreeSet<Option<&str>> = says.map(|(says, _)| Some(&**says)).collect();
            let parts = if is_one {
                vec![None]
            } else {
                says.into_iter().chain([None]).collect()
            };
            for part in parts {
                let only = |fact: &Fact| match part {
                    Some(says) => fact.only(says),
                    None if is_one => fact.clone(),
                    None => fact.assertion(),
                };
                let [o, theirs, m, x] = [&o, &theirs, &m, &x].map(only);
                let [b, s, r, n] = [&b, &s, &r, &n].map(only);
                let is_brought = if is_one { is_all } else { n != x };
                if x == o && (is_brought || s == theirs || s == b) {
                    assert_eq!(r, m, "{part:?} of {t:?} in {v}");
                } else if !of_reifiers && (m == o || m == theirs) && natural.conflicts.is_empty() {
                    assert_eq!(r, n, "{part:?} of {t:?} in {v}");
                }
            }
        }
        if !triples.is_empty() {
            let mut sides = [old, merged, made, &self.0[tip]].into_iter();
            assert!(!sides.all(|made| is_loaded(&made.content)) || is_loaded(&moved));
            return;
        }
        // Values that can be there in all of these versions.
        let contents = [
            &old.content,
            &merged.content,
            &made.content,
            &self.0[tip].content,
            &before,
            &other,
            &natural.content,
            &moved,
        ];
        let has_all = |x: &Element| contents.iter().all(|content| content.contains_key(x));
        let multi = self.is_multi();
        let is_value = |(u, v, key): &Element| match (v, key) {
            (None, Some(_)) => has_all(&(u.clone(), None, None)),
            (Some(v), Some(_)) if !multi => has_all(&(u.clone(), Some(v.clone()), None)),
            (Some(v), Some(_)) => [u, v]
                .iter()
                .all(|id| has_all(&((*id).clone(), None, None))),
            _ => false,
        };
        let keys = contents.iter().flat_map(|content| content.keys());
        for x in keys.filter(|x| is_value(x)).collect::<BTreeSet<_>>() {
            let [o, theirs, m, now, b, s, n, r] = contents.map(|content| content.get(x));
            if now == o && (natural.changed.contains_key(x) || s == theirs || s == b) {
                assert_eq!(r, m, "{x:?} in {v}");
            } else if (m == o || m == theirs) && !natural.conflicts.contains(x) {
                assert_eq!(r, n, "{x:?} in {v}");
            }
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
        counts.crossed_again += usize::from(self.rounds(a, b) > 1);
        counts.derived += usize::from(outcome.derived);
        counts.by_commits += usize::from(outcome.by_commits);
        self.check_base(&best, a, b);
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
    /// Merges whose common versions have merged each other before, too.
    crossed_again: usize,
    /// Merges that start from a value of the parallel edge of a triple that none of the common versions has;
    /// and those in which the values alone would tell something else about a triple than the commits.
    derived: usize,
    by_commits: usize,
    /// Merges with several bases that a rebase has made again, in the histories about one triple.
    again: usize,
    /// Merges in the histories that have changed nodes themselves, and those that have changed parallel
    /// edges.
    own_nodes: usize,
    own_edges: usize,
    /// Merges in the histories that the library has made and that are not explained.
    unexplained: usize,
}

/// What random histories are about.
#[derive(Clone, Copy, PartialEq)]
enum About {
    Graphs,
    /// Triples with annotations.
    Triples,
    /// One of them ([`crossed_history`]). Of the merges with several bases some are enough.
    OneTriple,
}

/// Tells the seed if a check fails.
struct Named(u64);

impl Drop for Named {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("failed with seed {}", self.0);
        }
    }
}

/// Checks merges with each of `rules` on random histories that were made with them.
fn merges_of(rules: &[Nodes], seeds: std::ops::Range<u64>, about: About) -> Counts {
    let mut counts = Counts::default();
    for seed in seeds {
        let _named = Named(seed);
        let mut rng = Rng(462 + seed);
        let foreign = seed % 4 == 0;
        let history = if about == About::OneTriple {
            let (history, again) = crossed_history(&mut rng, foreign);
            counts.again += again;
            history
        } else {
            let annotated = about == About::Triples;
            let multi = annotated || seed % 3 == 0;
            let steps = 8 + rng.below(14) as usize;
            // Where nodes may stand alone, they are entities of their own, too.
            let any = rules == [Nodes::Explicit] || seed % 5 == 0;
            let edits = match annotated {
                true => Edits::Annotations,
                false if any => Edits::Any,
                false => Edits::Edges,
            };
            random_history(&mut rng, steps, multi, foreign, rules, edits)
        };
        let mut check = |history: &History, versions: &[Snapshot], every: u64| {
            let every = if about == About::OneTriple {
                3 * every
            } else {
                every
            };
            for (a, ours) in versions.iter().enumerate() {
                for (b, theirs) in versions.iter().enumerate() {
                    if rng.below(every) != 0 {
                        continue;
                    }
                    let best = history.best(&history.0[a].holds, &history.0[b].holds);
                    let says_more = best.len() > 1 && history.0[a].facts != history.0[b].facts;
                    if about == About::OneTriple && !says_more {
                        continue;
                    }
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
        if seed % 8 == 0 && about != About::OneTriple {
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
    let counts = merges_of(&[Nodes::Explicit], seeds(160), About::Graphs);
    let enough = more([
        (counts.crossed, 1000),
        (counts.conflicts, 1000),
        (counts.baseless, 10),
    ]);
    assert!(enough, "{counts:?}");
    assert!(counts.unexplained * 100 < counts.merges, "{counts:?}");
    assert_eq!([counts.implied, counts.own_edges], [0; 2]);
}

/// The same where nodes follow from their edges, in all merges or in some.
#[test]
fn merges_that_imply_their_nodes_equal_their_definition() {
    for rules in [
        &[Nodes::Implied][..],
        &[Nodes::Explicit, Nodes::Implied][..],
    ] {
        let counts = merges_of(rules, seeds(160), About::Graphs);
        let enough = more([
            (counts.crossed, 1000),
            (counts.conflicts, 1000),
            (counts.baseless, 10),
            (counts.implied, 300),
            (counts.own_nodes, 15),
        ]);
        assert!(enough, "{counts:?}");
        assert!(counts.unexplained * 100 < counts.merges, "{counts:?}");
        assert_eq!(counts.own_edges, 0);
    }
}

/// The same for triples with annotations, each of which is an element, whether a version keeps it in
/// the parallel edge of its triple or in triples of a reifier.
#[test]
fn merges_of_annotated_triples_equal_their_definition() {
    let counts = merges_of(&[Nodes::Implied], seeds(60), About::Triples);
    let enough = more([
        (counts.crossed, 300),
        (counts.conflicts, 100),
        (counts.settled, 100),
        (counts.settled_crossed, 10),
        (counts.own_edges, 5),
    ]);
    assert!(enough, "{counts:?}");
}

/// The same where branches have merged each other about one triple, again and again and in different
/// orders. What they start from can be something that no version has said.
#[test]
fn crossed_merges_about_a_triple_equal_their_definition() {
    work::take(&work::STATEMENTS_COMPARED);
    let counts = merges_of(&[Nodes::Implied], seeds(180), About::OneTriple);
    let compared = work::take(&work::STATEMENTS_COMPARED);
    let enough = more([
        (counts.crossed_again, 100),
        (counts.conflicts, 30),
        (counts.again, 10),
        (counts.derived, 20),
        (counts.by_commits, 3),
        (compared, 500),
    ]);
    assert!(
        enough,
        "{counts:?}, {compared} pairs of common versions compared"
    );
}

/// A commit for each of some updates of one triple: `+a` brings an annotation that says "a", and `-a`
/// takes it.
fn annotate(on: &Snapshot, updates: &[String]) -> Snapshot {
    let reifies = format!("<{}> <<( <urn:s> <urn:p> <urn:o> )>>", rdf::RDF_REIFIES);
    updates.iter().fold(on.clone(), |on, update| {
        let (verb, says) = update.split_at(1);
        let note = format!("{reifies} ; <urn:note> \"{says}\"");
        let text = match verb {
            "+" => format!("INSERT DATA {{ [] {note} }}"),
            _ => format!("DELETE {{ ?r ?p ?o }} WHERE {{ ?r {note} ; ?p ?o }}"),
        };
        let (mut w, options) = (on.branch(), crate::sparql::UpdateOptions::default());
        crate::sparql::update(&mut w, &text, &options).unwrap();
        w.commit(update)
    })
}

/// What the annotations say.
fn annotations(s: &Snapshot) -> Vec<String> {
    let facts = statements(&content(s)).into_values();
    let notes = facts.flat_map(|said| said.fact().notes);
    let says = |note: String| note.strip_prefix("<urn:note> ").unwrap().replace('"', "");
    notes.map(|(note, _)| says(note)).collect()
}

/// An asserted triple with these annotations.
fn annotated(says: [&str; 2]) -> Snapshot {
    let g = rdf::parse(
        "<urn:s> <urn:p> <urn:o> .",
        rdf::Format::Turtle,
        &rdf::ParseOptions::default(),
        "",
    );
    annotate(&g.unwrap(), &says.map(|says| format!("+{says}")))
}

/// Something else has made a merge of parts of what its two sides say about a triple: it is asserted as in the
/// one, and has the annotation that the other one has. On a base that has taken that annotation back, only the
/// first part is as it was.
#[test]
fn a_triple_put_together_is_made_again_part_by_part() {
    let start = annotated(["b", "c"]);
    let noted = annotate(&start, &["+a".to_string()]);
    let mut w = noted.branch();
    let options = crate::sparql::UpdateOptions::default();
    crate::sparql::update(&mut w, "DELETE DATA { <urn:s> <urn:p> <urn:o> }", &options).unwrap();
    let theirs = w.commit("not asserted any more");

    let mut w = start.branch();
    let note = diff(&start, &noted).unwrap();
    w.apply_diff_with(&note, Nodes::Implied).unwrap();
    w.merging = Some(Merging::unexplained(&theirs));
    let made = w.commit("asserted, and with the annotation");
    assert_eq!(content(&made), content(&noted));

    let onto = annotate(&noted, &["-a".to_string()]);
    let moved = rebase_with(&made, &onto, Nodes::Implied).unwrap();
    assert_eq!(content(&moved), content(&start));
    // The other way round, nothing has been taken back.
    let onto = annotate(&start, &["+d".to_string()]);
    let moved = rebase_with(&made, &onto, Nodes::Implied).unwrap();
    assert_eq!(
        content(&moved),
        content(&annotate(&noted, &["+d".to_string()]))
    );
}

/// Two branches that merge each other in every round, after both have changed what is said about a
/// triple. Each one goes on from what the merges of the round before say. For the parallel edges alone,
/// that could not be seen any more after this many rounds.
#[test]
fn rounds_about_an_annotated_triple_take_the_same_work_after_any_number_of_them() {
    // What both do in a round, and the annotations afterwards. In the first case, one takes the older
    // one of two, and the other one adds a third. In the second one, one of two comes or goes, and
    // the other branch does the same and back.
    type Round = ([Vec<String>; 2], Vec<String>);
    let on = |n: usize| -> Round {
        let [old, last, new] = [n, n + 1, n + 2].map(|n| n.to_string());
        let updates = [vec![format!("-{old}")], vec![format!("+{new}")]];
        (updates, vec![last, new])
    };
    let back = |n: usize| -> Round {
        let [come, go] = ["+101", "-101"].map(str::to_string);
        let mut left = vec!["100".to_string()];
        let [there, back] = if n % 2 == 1 {
            left.push("101".into());
            [come, go]
        } else {
            [go, come]
        };
        ([vec![there.clone()], vec![there, back]], left)
    };
    let work = |round: &dyn Fn(usize) -> Round, rounds: usize| {
        let root = annotated(["100", "101"]);
        let mut sides = [root.clone(), root];
        for n in 100..100 + rounds {
            let ([main, dev], notes) = round(n);
            let [main, dev] = [annotate(&sides[0], &main), annotate(&sides[1], &dev)];
            let merge = |ours, theirs| merge_with(ours, theirs, "", None, Nodes::Implied).unwrap();
            taken();
            work::take(&work::STATEMENTS_COMPARED);
            sides = [merge(&main, &dev), merge(&dev, &main)];
            assert_eq!(sides.each_ref().map(annotations), [notes.clone(), notes]);
        }
        (taken(), work::take(&work::STATEMENTS_COMPARED))
    };
    for round in [&on as &dyn Fn(usize) -> Round, &back] {
        let [few, many] = [110, 130].map(|n| work(round, n));
        assert!(few == many && few.1 == 0, "{few:?}, {many:?}");
    }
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

/// A rebase makes every version again that a commit has merged, and those about which the caller decides, each
/// from one that is near.
#[test]
fn a_rebase_rebuilds_versions_from_near_ones() {
    let commit = |on: &Snapshot, node: &str, key: &str, value: i64| {
        let mut w = on.branch();
        w.set_node_attr(node, key, value).unwrap();
        w.commit("commit")
    };
    let theirs = || MergeOptions::default().with_resolution(Resolution::Theirs);
    let passed = |case: usize, n: i64| {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b", "c"]).unwrap();
        let root = g.commit("root");
        let (mut tip, mut other) = (root.clone(), root.clone());
        let mut onto = commit(&root, "c", "k", 1);
        for i in 0..n {
            match case {
                // Another branch is merged again and again, without a conflict or with one that is settled.
                0 | 1 => {
                    other = commit(&other, "b", "k", i);
                    tip = commit(&tip, ["a", "b"][case], "k", -i - 1);
                }
                // Every branch begins at the last version.
                2 => {
                    other = commit(&tip, "b", "k", i);
                    tip = commit(&tip, "a", "k", i);
                }
                // No merges, but every commit is in conflict with the new base.
                _ => {
                    tip = commit(&tip, "a", &i.to_string(), 1);
                    onto = commit(&onto, "a", &i.to_string(), 2);
                    continue;
                }
            }
            tip = merge_with(&tip, &other, "merge", None, theirs()).unwrap();
        }
        work::take(&work::COMMITS_PASSED);
        let moved = rebase_with(&tip, &onto, theirs()).unwrap();
        let passed = work::take(&work::COMMITS_PASSED);
        for node in ["a", "b"] {
            assert_eq!(moved.node_attrs(node), tip.node_attrs(node), "{case}");
        }
        passed
    };
    for case in 0..4 {
        let [few, many] = [50, 100].map(|n| passed(case, n));
        assert!(few > 50 && many < 5 * few / 2, "{case}: {few}, {many}");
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

/// The same for what is said about a triple: `main` brings or takes an annotation, and `dev` does so and
/// back. Both have another commit before they merge what the other one had before that. So no merge is
/// one of exactly the two versions that the next round starts from.
#[test]
fn a_search_for_what_was_said_that_takes_too_long_is_an_error() {
    let small = std::thread::Builder::new().stack_size(512 << 10);
    let merge =
        |ours: &Snapshot, theirs: &Snapshot| merge_with(ours, theirs, "", None, Nodes::Implied);
    let toggle = |says: &[String]| {
        let [come, go] = ["+a", "-a"].map(str::to_string);
        if says.len() == 2 {
            [go, come]
        } else {
            [come, go]
        }
    };
    let search = small.spawn(move || {
        let root = annotated(["a", "b"]);
        let (mut main, mut dev) = (root.clone(), root);
        for round in 1.. {
            let [there, back] = toggle(&annotations(&main));
            let ours = annotate(&main, std::slice::from_ref(&there));
            let theirs = annotate(&dev, &[there, back]);
            let [later, last] = [&ours, &theirs].map(|v| v.branch().commit("something else"));
            let merged = [merge(&later, &theirs), merge(&last, &ours)];
            let [Ok(one), Ok(other)] = merged else {
                return (round, [ours, theirs], merged.map(|m| m.unwrap_err()));
            };
            assert_eq!(
                [&one, &other].map(annotations),
                [annotations(&ours), annotations(&ours)]
            );
            (main, dev) = (one, other);
        }
        unreachable!("the search has a limit")
    });
    let (round, [main, dev], errors) = search.unwrap().join().unwrap();
    let limit = super::MAX_PAIRS;
    assert!((limit..limit + 5).contains(&round), "{round}");
    for error in errors {
        let expected =
            "what is said about <<( <urn:s> <urn:p> <urn:o> )>> has changed on both sides";
        assert!(
            matches!(&error, Error::LimitExceeded(m) if m.starts_with(expected)),
            "{error}"
        );
    }
    // As the message says, the same on both sides is a way out, for later merges too.
    let [there, _] = toggle(&annotations(&dev));
    let dev = annotate(&dev, &[there]);
    let settled = merge(&main, &dev).unwrap();
    assert_eq!(annotations(&settled), annotations(&main));
    let next = merge(&settled, &annotate(&dev, &["-b".to_string()])).unwrap();
    assert!(annotations(&next).iter().all(|says| says == "a"));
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
fn a_settled_merge_is_known_as_the_one_that_the_other_rule_makes() {
    let mut g = Graph::undirected();
    g.add_nodes(["a", "b"]).unwrap();
    let start = g.commit("two nodes");
    let mut w = start.branch();
    w.remove_node("b").unwrap();
    let removed = w.commit("one node");
    let mut w = start.branch();
    w.add_edge("a", "b", 1).unwrap();
    let linked = w.commit("an edge");

    // Where nodes follow from their edges, this is no conflict and gives the same.
    let wins = MergeOptions::new().with_resolution(Resolution::Theirs);
    let settled = merge_with(&removed, &linked, "settled", None, wins).unwrap();
    let dir = TempDir::new();
    let repo = Repository::init(&dir.0).unwrap();
    let id = repo.store(&settled).unwrap();
    let loaded = Repository::open(&dir.0).unwrap().load(id).unwrap();
    for version in [settled, loaded] {
        assert_eq!(version.meta().made_with(), Some(Nodes::Implied));
        let own = version.meta().delta.own_nodes();
        assert_eq!(
            own.iter()
                .map(|n| version.names().get(*n).to_string())
                .collect::<Vec<_>>(),
            ["b"]
        );
    }
}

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

    // Linked nodes that it has removed itself go again. What others have made of them is a question for each.
    let edited = |on: &Snapshot, edit: &dyn Fn(&mut Graph)| {
        let mut w = on.branch();
        edit(&mut w);
        w.commit("")
    };
    let linked = edited(&root, &|w| {
        w.add_edges([("a", "b", 1), ("a", "c", 1), ("b", "c", 1)])
            .unwrap();
    });
    let removed = edited(&set(&linked, "a"), &|w| {
        w.remove_nodes(["b", "c"]).unwrap();
        w.merging = Some(Merging::unexplained(&set(&linked, "b")));
    });
    let nodes = |s: &Snapshot| s.nodes().len();
    let elsewhere = edited(&linked, &|w| w.add_node("d").unwrap());
    assert_eq!(nodes(&rebase(&removed, &elsewhere).unwrap()), 2);
    let used = edited(&linked, &|w| {
        w.set_weights([("a", "b", 5), ("a", "c", 5)]).unwrap();
    });
    let Err(Error::ReplayConflict { conflicts, .. }) = rebase(&removed, &used) else {
        panic!("no question");
    };
    let expected = ["b", "c"].map(|node| Conflict::NodeInUse {
        node: node.into(),
        edges: vec![("a".into(), node.into())],
    });
    assert_eq!(conflicts, expected);
    for (side, count) in [(Resolution::Ours, 3), (Resolution::Theirs, 1)] {
        let options = MergeOptions::new().with_resolution(side);
        let moved = rebase_with(&removed, &used, options).unwrap();
        assert_eq!(nodes(&moved), count);
    }

    // Its change of `a` is no commit's, but it counts as one.
    let later = merge(&merged, &set(&theirs, "c"), "merge theirs again").unwrap();
    assert_eq!(has(&later), [false, true, true]);
    let crossed = merge(&set(&theirs, "c"), &merged, "merge that merge").unwrap();
    assert_eq!(has(&crossed), [false, true, true]);
}
