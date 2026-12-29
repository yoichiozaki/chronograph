//! Datasets (sets of quads), canonical N-Quads, RDFC-1.0 canonicalization and the stable blank
//! node labels of parsed snapshots.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::canon::{self, Budget, HashAlgorithm, default_work_limit};
use super::term::{Quad, Term, Triple, write_quad};
use crate::cancel;
use crate::error::Result;
use crate::sha256::{Sha256, hex};

/// An RDF dataset: a set of quads (triples of the default graph have no graph name). The quads
/// are kept sorted and without duplicates. Empty named graphs are not represented (as in
/// N-Quads).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Dataset {
    quads: Vec<Quad>,
}

impl Dataset {
    /// The empty dataset.
    pub fn new() -> Dataset {
        Dataset::default()
    }

    /// The dataset of `quads` (duplicates are merged).
    pub fn from_quads<I: IntoIterator<Item = Quad>>(quads: I) -> Dataset {
        let mut quads: Vec<Quad> = quads.into_iter().collect();
        cancel::sort(&mut quads);
        quads.dedup();
        Dataset { quads }
    }

    /// The RDF merge with another dataset: the quads of both. Labels of blank nodes are local to a
    /// dataset, so a blank node of `other` whose label `self` uses gets another label, also inside
    /// triple terms and as the name of a graph. Quads without blank nodes that are in both
    /// become one.
    ///
    /// ```
    /// use chronograph_core::rdf::{Format, parse_dataset};
    ///
    /// let of = |name: &str| {
    ///     let doc = format!("_:x <http://ex/name> \"{name}\" .\n<http://ex/s> <http://ex/p> \"1\" .");
    ///     parse_dataset(&doc, Format::NTriples, None)
    /// };
    /// let both = of("Ann")?.merge(of("Ben")?);
    /// assert_eq!((both.len(), both.blank_node_count()), (3, 2));
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn merge(self, other: Dataset) -> Dataset {
        let mut taken: HashSet<Arc<str>> = HashSet::new();
        for q in &self.quads {
            cancel::poll();
            for_each_blank(q, &mut |label| {
                taken.insert(label.clone());
            });
        }
        let mut names: HashMap<Arc<str>, Arc<str>> = HashMap::new();
        let mut clashes: Vec<Arc<str>> = Vec::new();
        for q in &other.quads {
            cancel::poll();
            for_each_blank(q, &mut |label| {
                if names.insert(label.clone(), label.clone()).is_none() && taken.contains(label) {
                    clashes.push(label.clone());
                }
            });
        }
        let mut theirs = other.quads;
        if !clashes.is_empty() {
            taken.extend(names.keys().cloned());
            for label in clashes {
                cancel::poll();
                let fresh = (1..)
                    .map(|n| Arc::<str>::from(format!("{label}m{n}")))
                    .find(|fresh| taken.insert(fresh.clone()))
                    .expect("an unused label");
                names.insert(label, fresh);
            }
            theirs = theirs.iter().map(|q| relabel_quad(q, &names)).collect();
            cancel::sort(&mut theirs);
        }
        Dataset {
            quads: union_sorted(self.quads.into_iter(), theirs),
        }
    }

    /// The quads, sorted.
    pub fn quads(&self) -> &[Quad] {
        &self.quads
    }

    /// The quads, sorted.
    pub fn into_quads(self) -> Vec<Quad> {
        self.quads
    }

    /// Number of quads.
    pub fn len(&self) -> usize {
        self.quads.len()
    }

    /// Whether there is no quad.
    pub fn is_empty(&self) -> bool {
        self.quads.is_empty()
    }

    /// The names of the named graphs, sorted.
    pub fn graph_names(&self) -> Vec<&Term> {
        let mut names: Vec<&Term> = self.quads.iter().filter_map(|q| q.graph.as_ref()).collect();
        cancel::sort(&mut names);
        names.dedup();
        names
    }

    /// Number of distinct blank nodes (also inside triple terms and as graph names).
    pub fn blank_node_count(&self) -> usize {
        canon::count_blank_nodes(&self.quads)
    }

    /// The dataset in canonical N-Quads syntax with its own blank node labels: one quad per line,
    /// lines in code point order, each ending with a line feed.
    pub fn to_nquads(&self) -> String {
        sorted_lines(self.quads.iter().map(|q| {
            let mut line = String::new();
            write_quad(&mut line, q);
            line
        }))
    }

    /// RDFC-1.0 canonicalization. `LimitExceeded` when the work limit is reached.
    pub fn canonicalize(&self, options: &CanonicalOptions) -> Result<Canonical> {
        let limit = options
            .work_limit
            .unwrap_or_else(|| default_work_limit(self.blank_node_count()));
        let mut budget = Budget::new(limit);
        let refs: Vec<&Quad> = self.quads.iter().collect();
        let labeling = canon::label(&refs, options.hash, &mut budget)?;
        let index: HashMap<&Arc<str>, usize> = labeling
            .labels
            .iter()
            .enumerate()
            .map(|(i, l)| (l, i))
            .collect();
        let names: HashMap<Arc<str>, Arc<str>> = labeling
            .labels
            .iter()
            .map(|l| {
                cancel::poll();
                (
                    l.clone(),
                    Arc::from(format!("c14n{}", labeling.canonical[index[l]])),
                )
            })
            .collect();
        let dataset = Dataset::from_quads(self.quads.iter().map(|q| relabel_quad(q, &names)));
        let issued = labeling
            .order
            .iter()
            .map(|&b| {
                cancel::poll();
                (
                    labeling.labels[b].to_string(),
                    format!("c14n{}", labeling.canonical[b]),
                )
            })
            .collect();
        Ok(Canonical {
            nquads: dataset.to_nquads(),
            issued,
            dataset,
            work: budget.used,
        })
    }

    /// Whether the two datasets are isomorphic (equal up to blank node labels), by comparing
    /// their RDFC-1.0 canonical forms.
    pub fn is_isomorphic(&self, other: &Dataset, options: &CanonicalOptions) -> Result<bool> {
        if self.len() != other.len() {
            return Ok(false);
        }
        Ok(self.canonicalize(options)?.nquads == other.canonicalize(options)?.nquads)
    }
}

/// The text of `lines` in code point order.
pub(crate) fn sorted_lines(lines: impl Iterator<Item = String>) -> String {
    let mut lines: Vec<String> = lines.inspect(|_| cancel::poll()).collect();
    cancel::sort(&mut lines);
    lines.concat()
}

/// Options of [`Dataset::canonicalize`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CanonicalOptions {
    /// The hash algorithm (SHA-256 by default).
    pub hash: HashAlgorithm,
    /// The work limit; `None` for [`canon::default_work_limit`] of the dataset's blank nodes.
    pub work_limit: Option<u64>,
}

/// The result of RDFC-1.0 canonicalization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Canonical {
    nquads: String,
    issued: Vec<(String, String)>,
    dataset: Dataset,
    work: u64,
}

impl Canonical {
    /// The serialized canonical form: canonical N-Quads, lines in code point order.
    pub fn nquads(&self) -> &str {
        &self.nquads
    }

    /// The issued identifiers: `(input label, canonical label)` in issuance order.
    pub fn issued(&self) -> &[(String, String)] {
        &self.issued
    }

    /// The canonicalized dataset (blank nodes labelled `c14n0`, `c14n1`, ...).
    pub fn dataset(&self) -> &Dataset {
        &self.dataset
    }

    /// The units of work used (see [`canon::default_work_limit`]).
    pub fn work(&self) -> u64 {
        self.work
    }
}

fn relabel_term(t: &Term, names: &HashMap<Arc<str>, Arc<str>>) -> Term {
    match t {
        Term::BlankNode(b) => Term::blank_unchecked(names[b.label_arc()].clone()),
        Term::Triple(tr) => {
            let mut any = false;
            for_each_blank_in_term(t, &mut |_| any = true);
            if !any {
                return t.clone();
            }
            Term::from(Triple::unchecked(
                relabel_term(tr.subject(), names),
                tr.predicate().clone(),
                relabel_term(tr.object(), names),
            ))
        }
        _ => t.clone(),
    }
}

pub(crate) fn for_each_blank_in_term(t: &Term, f: &mut dyn FnMut(&Arc<str>)) {
    match t {
        Term::BlankNode(b) => f(b.label_arc()),
        Term::Triple(tr) => {
            for_each_blank_in_term(tr.subject(), f);
            for_each_blank_in_term(tr.object(), f);
        }
        _ => {}
    }
}

/// Calls `f` with the label of every blank node of a quad, also inside triple terms.
fn for_each_blank(q: &Quad, f: &mut dyn FnMut(&Arc<str>)) {
    for_each_blank_in_term(&q.subject, f);
    for_each_blank_in_term(&q.object, f);
    if let Some(g) = &q.graph {
        for_each_blank_in_term(g, f);
    }
}

/// The union of two sorted lists without duplicates, as such a list.
fn union_sorted(a: impl Iterator<Item = Quad>, b: Vec<Quad>) -> Vec<Quad> {
    let mut out = Vec::with_capacity(a.size_hint().0 + b.len());
    let mut b = b.into_iter().peekable();
    for q in a {
        cancel::poll();
        while let Some(r) = b.next_if(|r| *r < q) {
            out.push(r);
        }
        b.next_if_eq(&q);
        out.push(q);
    }
    out.extend(b);
    out
}

/// `q` with blank node labels replaced through `names`.
pub(crate) fn relabel_quad(q: &Quad, names: &HashMap<Arc<str>, Arc<str>>) -> Quad {
    cancel::poll();
    Quad {
        subject: relabel_term(&q.subject, names),
        predicate: q.predicate.clone(),
        object: relabel_term(&q.object, names),
        graph: q.graph.as_ref().map(|g| relabel_term(g, names)),
    }
}

/// Whether a term is or contains a blank node.
fn has_blank(t: &Term) -> bool {
    match t {
        Term::BlankNode(_) => true,
        Term::Triple(tr) => has_blank(tr.subject()) || has_blank(tr.object()),
        _ => false,
    }
}

/// Whether a quad mentions a blank node (also inside a triple term or as its graph name).
pub(crate) fn quad_has_blank(q: &Quad) -> bool {
    has_blank(&q.subject) || has_blank(&q.object) || q.graph.as_ref().is_some_and(has_blank)
}

fn blank_labels<'q>(t: &'q Term, out: &mut Vec<&'q Arc<str>>) {
    match t {
        Term::BlankNode(b) => out.push(b.label_arc()),
        Term::Triple(tr) => {
            blank_labels(tr.subject(), out);
            blank_labels(tr.object(), out);
        }
        _ => {}
    }
}

/// Appends the labels of the blank nodes of a quad, also of those inside triple terms.
pub(crate) fn quad_labels<'q>(q: &'q Quad, out: &mut Vec<&'q Arc<str>>) {
    blank_labels(&q.subject, out);
    blank_labels(&q.object, out);
    if let Some(g) = &q.graph {
        blank_labels(g, out);
    }
}

/// The digits of a component's hash that are in the labels of its blank nodes.
const KEY_DIGITS: usize = 32;

/// Blank nodes that hang together: any two of them occur in a common quad (also inside triple
/// terms or as its graph name) or are linked by a chain of such quads.
pub(crate) struct Component {
    /// The SHA-256 of the canonical N-Quads of the quads that mention them, in hexadecimal.
    hash: String,
    /// Their labels and canonical numbers.
    pub(crate) nodes: Vec<(Arc<str>, usize)>,
}

impl Component {
    /// The part of the hash that is in the labels, unless another component shares it.
    pub(crate) fn key(&self) -> &str {
        &self.hash[..KEY_DIGITS]
    }
}

/// The components of the blank nodes of `quads` (a set of quads that all mention blank nodes),
/// in the order of their first quads, each canonicalized with RDFC-1.0. The work limit (`None`
/// for the default) bounds all the canonicalizations.
pub(crate) fn components(quads: &[&Quad], work_limit: Option<u64>) -> Result<Vec<Component>> {
    let mut index: HashMap<&Arc<str>, usize> = HashMap::new();
    let mut nodes: Vec<&Arc<str>> = Vec::new();
    let mut parent: Vec<usize> = Vec::new();
    let mut quad_node: Vec<usize> = Vec::with_capacity(quads.len());
    let mut labels = Vec::new();
    for q in quads {
        cancel::poll();
        labels.clear();
        quad_labels(q, &mut labels);
        let mut first: Option<usize> = None;
        for &label in &labels {
            let n = *index.entry(label).or_insert_with(|| {
                nodes.push(label);
                parent.push(parent.len());
                parent.len() - 1
            });
            match first {
                None => first = Some(n),
                Some(f) => {
                    let (a, b) = (find(&mut parent, f), find(&mut parent, n));
                    if a != b {
                        parent[a.max(b)] = a.min(b);
                    }
                }
            }
        }
        quad_node.push(first.expect("every quad mentions a blank node"));
    }
    let mut budget = Budget::new(work_limit.unwrap_or_else(|| default_work_limit(parent.len())));
    // Components in order of their first quad, each with its label if it has only one.
    let mut size = vec![0usize; parent.len()];
    for n in 0..parent.len() {
        size[find(&mut parent, n)] += 1;
    }
    let mut component_of_root: HashMap<usize, usize> = HashMap::new();
    let mut components: Vec<(Option<&Arc<str>>, Vec<&Quad>)> = Vec::new();
    for (q, &n) in quads.iter().zip(&quad_node) {
        cancel::poll();
        let root = find(&mut parent, n);
        let c = *component_of_root.entry(root).or_insert_with(|| {
            components.push(((size[root] == 1).then(|| nodes[root]), Vec::new()));
            components.len() - 1
        });
        components[c].1.push(q);
    }
    let mut done = Vec::with_capacity(components.len());
    for (single, quads) in &components {
        cancel::poll_by(4);
        let labeling = match single {
            Some(label) => canon::Labeling::single((*label).clone()),
            None => canon::label(quads, HashAlgorithm::Sha256, &mut budget)?,
        };
        done.push(Component {
            hash: content_hash(&labeling, quads),
            nodes: labeling
                .labels
                .into_iter()
                .zip(labeling.canonical)
                .collect(),
        });
    }
    Ok(done)
}

/// The SHA-256 of the canonical N-Quads of `quads`, in hexadecimal.
fn content_hash(labeling: &canon::Labeling, quads: &[&Quad]) -> String {
    let mut h = Sha256::new();
    h.update(labeling.nquads(quads).as_bytes());
    hex(&h.finish())
}

/// The [`Component::key`] of a component of one blank node, with this label, that all of `quads`
/// mention.
pub(crate) fn key_of_one(label: Arc<str>, quads: &[&Quad]) -> String {
    let mut hash = content_hash(&canon::Labeling::single(label), quads);
    hash.truncate(KEY_DIGITS);
    hash
}

/// The stable label of the blank node with the canonical number `node` (`None` if it is the only
/// one of its component) in the copy number `copy` of the component with this key.
pub(crate) fn stable_label(key: &str, copy: usize, node: Option<usize>) -> String {
    let mut label = format!("b{key}");
    if copy > 0 {
        label.push_str(&format!("x{copy}"));
    }
    if let Some(n) = node {
        label.push_str(&format!("_{n}"));
    }
    label
}

/// The arguments of [`stable_label`] for `label`, if it is such a label.
pub(crate) fn parse_stable_label(label: &str) -> Option<(&str, usize, Option<usize>)> {
    let (rest, node) = match label.rsplit_once('_') {
        Some((rest, n)) => (rest, Some(n.parse().ok()?)),
        None => (label, None),
    };
    let (rest, copy) = match rest.rsplit_once('x') {
        Some((rest, n)) => (rest, n.parse().ok()?),
        None => (rest, 0),
    };
    let key = rest.strip_prefix('b')?;
    (stable_label(key, copy, node) == label).then_some((key, copy, node))
}

/// Whether `label` is one that [`stable_labels`] can give, so that it follows from the content of a
/// document.
pub(crate) fn is_content_label(label: &str) -> bool {
    let hex = |c: u8| matches!(c, b'0'..=b'9' | b'a'..=b'f');
    parse_stable_label(label)
        .is_some_and(|(key, _, _)| matches!(key.len(), 32 | 64) && key.bytes().all(hex))
}

/// Stable labels for the blank nodes of `quads` (a set of quads that all mention blank
/// nodes), invariant under isomorphism.
///
/// Blank nodes that occur in a common quad (also inside triple terms or as graph names) belong
/// to one component. Each component is canonicalized on its own with RDFC-1.0, and its
/// canonical N-Quads are hashed (SHA-256) into `H`. A blank node is labelled `b` followed by the
/// first 32 hexadecimal digits of `H` (all 64 if two different components share those 32), then
/// `x` and a copy number for the second and later of several isomorphic components, then `_`
/// and its canonical number for components of more than one blank node. A label therefore
/// depends only on its component: re-importing a graph keeps the labels of every component that
/// did not change. The work limit (`None` for the default) bounds all the canonicalizations.
pub(crate) fn stable_labels(
    quads: &[&Quad],
    work_limit: Option<u64>,
) -> Result<HashMap<Arc<str>, Arc<str>>> {
    let done = components(quads, work_limit)?;
    // Copies (isomorphic components) and short-key collisions.
    let mut copies: HashMap<&str, usize> = HashMap::new();
    let mut copy_number = Vec::with_capacity(done.len());
    for d in &done {
        let n = copies.entry(d.hash.as_str()).or_insert(0);
        copy_number.push(*n);
        *n += 1;
    }
    let mut short: HashMap<&str, &str> = HashMap::new();
    let mut collided: HashSet<&str> = HashSet::new();
    for d in &done {
        let key = &d.hash[..32];
        match short.get(key) {
            Some(other) if *other != d.hash.as_str() => {
                collided.insert(key);
            }
            _ => {
                short.insert(key, d.hash.as_str());
            }
        }
    }
    let mut out = HashMap::with_capacity(done.iter().map(|d| d.nodes.len()).sum());
    for (d, copy) in done.iter().zip(copy_number) {
        let key = if collided.contains(d.key()) {
            &d.hash[..]
        } else {
            d.key()
        };
        for (label, n) in &d.nodes {
            cancel::poll();
            let n = (d.nodes.len() > 1).then_some(*n);
            out.insert(label.clone(), Arc::from(stable_label(key, copy, n)));
        }
    }
    Ok(out)
}

/// The parts of a label that [`stable_labels`] gives: `b` with the digits of the hash, the copy
/// number (0 without one) and the rest, which tells the blank nodes of a component apart. Any
/// other label is a base of its own.
fn split_label(label: &str) -> (&str, u64, &str) {
    let hash = label.strip_prefix('b').map_or(0, |digits| {
        let hex = |c: &u8| matches!(c, b'0'..=b'9' | b'a'..=b'f');
        digits.bytes().take_while(hex).count()
    });
    let number = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    if hash == 32 || hash == 64 {
        let (base, tail) = label.split_at(1 + hash);
        let (copy, rest) = tail.split_at(tail.find('_').unwrap_or(tail.len()));
        let copy = match copy.strip_prefix('x') {
            Some(n) if number(n) && !n.starts_with('0') => n.parse().ok(),
            None if copy.is_empty() => Some(0),
            _ => None,
        };
        if let Some(copy) = copy
            && (rest.is_empty() || number(&rest[1..]))
        {
            return (base, copy, rest);
        }
    }
    (label, 0, "")
}

/// The labels of the blank nodes of a component, each with its part that the others lack.
type ComponentLabels<'l> = Vec<(&'l Arc<str>, &'l str)>;

/// New labels for those of the blank nodes `labels` whose label is in `taken`, so that they can
/// join a dataset that has the labels `taken`. The blank nodes of a component get the next free
/// copy number together, so a union of datasets with stable labels has stable labels again. (A
/// label of another form counts as a component.)
pub(crate) fn labels_apart(
    labels: &BTreeSet<Arc<str>>,
    taken: &BTreeSet<Arc<str>>,
) -> HashMap<Arc<str>, Arc<str>> {
    let mut components: BTreeMap<(&str, u64), ComponentLabels<'_>> = BTreeMap::new();
    for label in labels {
        cancel::poll();
        let (base, copy, rest) = split_label(label);
        let nodes = components.entry((base, copy)).or_default();
        nodes.push((label, rest));
    }
    let mut last: HashMap<&str, u64> = HashMap::new();
    let mut out = HashMap::new();
    for ((base, _), nodes) in &components {
        if !nodes.iter().any(|(label, _)| taken.contains(*label)) {
            continue;
        }
        let copy = last.entry(base).or_insert(0);
        loop {
            *copy += 1;
            let new: Vec<Arc<str>> = nodes
                .iter()
                .inspect(|_| cancel::poll())
                .map(|(_, rest)| format!("{base}x{copy}{rest}").into())
                .collect();
            if new
                .iter()
                .all(|n| !taken.contains(n) && !labels.contains(n))
            {
                out.extend(nodes.iter().map(|(label, _)| (*label).clone()).zip(new));
                break;
            }
        }
    }
    out
}

/// Calls `f` with the label of every blank node in a node ID: itself, or inside a triple term.
pub(crate) fn for_each_blank_in_id(id: &str, f: &mut dyn FnMut(&Arc<str>)) {
    if (id.starts_with("_:") || id.starts_with("<<("))
        && let Ok(term) = Term::from_node_id(id)
    {
        for_each_blank_in_term(&term, f);
    }
}

/// The node ID `id` with new labels for the blank nodes that `new` has, `None` if it has none of
/// them.
pub(crate) fn relabel_id(id: &str, new: &HashMap<Arc<str>, Arc<str>>) -> Option<String> {
    let mut names: HashMap<Arc<str>, Arc<str>> = HashMap::new();
    let mut changed = false;
    for_each_blank_in_id(id, &mut |label| {
        let name = new.get(label);
        changed |= name.is_some();
        names.insert(label.clone(), name.unwrap_or(label).clone());
    });
    let term = changed.then(|| Term::from_node_id(id).ok()).flatten()?;
    Some(relabel_term(&term, &names).to_node_id())
}

fn find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

/// The quads that mention blank nodes, and the others.
fn split_blank(quads: &[Quad]) -> (Vec<&Quad>, Vec<&Quad>) {
    let quads = quads.iter().inspect(|_| cancel::poll());
    quads.partition(|q| quad_has_blank(q))
}

/// A dataset whose blank nodes have stable labels, in two sorted parts without duplicates.
pub(crate) struct Labelled<'q> {
    /// The quads without blank nodes, which are as they were.
    pub(crate) ground: Vec<&'q Quad>,
    /// Those that mention blank nodes.
    pub(crate) blank: Vec<Quad>,
}

impl<'q> Labelled<'q> {
    /// Labels the blank nodes of `quads` (sorted, without duplicates; see [`stable_labels`]).
    pub(crate) fn new(quads: &'q [Quad], work_limit: Option<u64>) -> Result<Labelled<'q>> {
        let (blank, ground) = split_blank(quads);
        let names = stable_labels(&blank, work_limit)?;
        let mut blank: Vec<Quad> = blank.iter().map(|q| relabel_quad(q, &names)).collect();
        cancel::sort(&mut blank);
        Ok(Labelled { ground, blank })
    }

    /// The parts of `quads` (sorted, without duplicates), whose blank nodes keep their labels.
    pub(crate) fn as_they_are(quads: &'q [Quad]) -> Labelled<'q> {
        let (blank, ground) = split_blank(quads);
        let blank = blank
            .into_iter()
            .inspect(|_| cancel::poll())
            .cloned()
            .collect();
        Labelled { ground, blank }
    }

    /// The first part, followed by the second.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Quad> {
        self.ground.iter().copied().chain(&self.blank)
    }

    /// The position of `quad` in [`Labelled::iter`], if the dataset has it.
    pub(crate) fn position(&self, quad: &Quad) -> Option<usize> {
        if quad_has_blank(quad) {
            let at = self.blank.binary_search(quad).ok()?;
            Some(self.ground.len() + at)
        } else {
            self.ground.binary_search(&quad).ok()
        }
    }
}
