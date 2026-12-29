//! RDF Dataset Canonicalization (RDFC-1.0, W3C Recommendation 2024), with SHA-256 or SHA-384
//! and a work limit against "poison" datasets.
//!
//! The algorithm is implemented as specified: first-degree hashes, canonical identifiers for
//! unique hashes in code point order, then Hash N-Degree Quads with permutations of related
//! blank nodes for the rest. Hash N-Degree Quads runs on an explicit stack, so deep gossip paths
//! (long chains of indistinguishable blank nodes) cannot overflow the call stack.
//!
//! The hashes of RDFC-1.0 leave out some parts of a quad, so its choices can be equal although no
//! automorphism exchanges the blank nodes, and it does not say which one to take. Here the
//! smallest list of whole quads decides ([`State::numbered_quads`]). When Hash N-Degree Quads has
//! examined a permutation, everything that can be reached from its nodes is numbered, so choices
//! whose lists are equal too differ by an automorphism, and either gives the same text.
//!
//! RDF 1.2 triple terms are outside RDFC-1.0, which is defined on RDF 1.1 datasets. Chronograph
//! extends it conservatively: a blank node inside a triple term is a component of the quad, it
//! is replaced by `_:a`/`_:z` in first-degree hashes like any other, and its position in Hash
//! Related Blank Node is the path of positions from the quad (`o` for the object, then `s`/`o`
//! inside each enclosing triple term, for example `os`) followed by the predicates on that path.
//! Datasets without triple terms are canonicalized exactly as RDFC-1.0 specifies.

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::sha384::Sha384;
use super::term::{Quad, Term, write_iri, write_literal};
use crate::cancel;
use crate::error::{Error, Result};
use crate::sha256::Sha256;

/// The hash algorithm of RDFC-1.0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HashAlgorithm {
    /// SHA-256, the default.
    #[default]
    Sha256,
    /// SHA-384.
    Sha384,
}

impl HashAlgorithm {
    /// `"sha256"` or `"sha384"`.
    pub fn name(self) -> &'static str {
        match self {
            HashAlgorithm::Sha256 => "sha256",
            HashAlgorithm::Sha384 => "sha384",
        }
    }

    /// Parses `"sha256"` / `"sha384"` (also `"SHA-256"`, `"SHA384"`, ...).
    pub fn from_name(name: &str) -> Option<HashAlgorithm> {
        match name.to_ascii_lowercase().replace('-', "").as_str() {
            "sha256" => Some(HashAlgorithm::Sha256),
            "sha384" => Some(HashAlgorithm::Sha384),
            _ => None,
        }
    }

    fn hex(self, data: &[u8]) -> String {
        let bytes: Vec<u8> = match self {
            HashAlgorithm::Sha256 => {
                let mut h = Sha256::new();
                h.update(data);
                h.finish().to_vec()
            }
            HashAlgorithm::Sha384 => {
                let mut h = Sha384::new();
                h.update(data);
                h.finish().to_vec()
            }
        };
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            out.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
            out.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
        }
        out
    }
}

/// Fixed part of the default work limit.
pub const DEFAULT_WORK_BASE: u64 = 1_000_000;
/// Work allowed per blank node by the default limit.
pub const DEFAULT_WORK_PER_BLANK_NODE: u64 = 1_000;

/// The default work limit for a dataset with `blank_nodes` blank nodes:
/// [`DEFAULT_WORK_BASE`] + [`DEFAULT_WORK_PER_BLANK_NODE`] × `blank_nodes`. Work is counted
/// in Hash N-Degree Quads calls, the related blank nodes they hash, the permutations they
/// examine (one unit per permutation and per node in it), the identifiers copied for them and
/// the blank nodes in the quads that are compared where hashes are equal;
/// blank nodes that their first-degree hashes tell apart need none. A unit takes a few hundred
/// nanoseconds in an optimized build, so the base stops a poison dataset within about half a
/// second.
pub fn default_work_limit(blank_nodes: usize) -> u64 {
    DEFAULT_WORK_BASE.saturating_add(DEFAULT_WORK_PER_BLANK_NODE.saturating_mul(blank_nodes as u64))
}

/// A work budget shared by the canonicalization steps of one operation.
#[derive(Debug)]
pub(crate) struct Budget {
    pub(crate) used: u64,
    pub(crate) limit: u64,
}

impl Budget {
    pub(crate) fn new(limit: u64) -> Budget {
        Budget { used: 0, limit }
    }

    fn charge(&mut self, n: u64) -> Result<()> {
        cancel::poll_by(n as usize);
        self.used = self.used.saturating_add(n);
        if self.used > self.limit {
            return Err(Error::LimitExceeded(format!(
                "RDFC-1.0 canonicalization stopped after {} units of work (the limit is {}): the \
                 dataset has many blank nodes that only long Hash N-Degree Quads computations \
                 can tell apart (for example a large clique or a long chain of identical blank \
                 nodes); raise the work limit if the input is trusted",
                self.used, self.limit
            )));
        }
        Ok(())
    }
}

/// Deepest recursion of Hash N-Degree Quads (on the explicit stack), which bounds its memory.
const MAX_DEPTH: usize = 100_000;

/// A blank node occurrence in a quad: position path, predicates on the path, blank node index.
struct Occurrence {
    position: String,
    predicates: String,
    node: usize,
}

/// Calls `f` for every blank node of `term` at position `position` (with `predicates`).
fn blanks_in(
    term: &Term,
    position: &mut String,
    predicates: &mut String,
    f: &mut dyn FnMut(&str, &str, &Arc<str>),
) {
    match term {
        Term::BlankNode(b) => f(position, predicates, b.label_arc()),
        Term::Triple(t) => {
            let (pl, ql) = (position.len(), predicates.len());
            predicates.push('<');
            predicates.push_str(t.predicate().as_str());
            predicates.push('>');
            position.push('s');
            blanks_in(t.subject(), position, predicates, f);
            position.truncate(pl);
            position.push('o');
            blanks_in(t.object(), position, predicates, f);
            position.truncate(pl);
            predicates.truncate(ql);
        }
        _ => {}
    }
}

/// Calls `f(position, predicates, label)` for every blank node of a quad: subject, object (and
/// inside triple terms), graph name.
pub(crate) fn for_each_blank(q: &Quad, mut f: impl FnMut(&str, &str, &Arc<str>)) {
    let mut predicates = format!("<{}>", q.predicate.as_str());
    let mut position = String::from("s");
    blanks_in(&q.subject, &mut position, &mut predicates, &mut f);
    position.clear();
    position.push('o');
    blanks_in(&q.object, &mut position, &mut predicates, &mut f);
    if let Some(g) = &q.graph {
        position.clear();
        position.push('g');
        predicates.clear();
        blanks_in(g, &mut position, &mut predicates, &mut f);
    }
}

/// Appends the canonical N-Triples form of `t` with blank node labels replaced by `name`.
pub(crate) fn write_term_mapped(out: &mut String, t: &Term, name: &dyn Fn(&Arc<str>) -> String) {
    match t {
        Term::Iri(i) => write_iri(out, i.as_str()),
        Term::BlankNode(b) => {
            out.push_str("_:");
            out.push_str(&name(b.label_arc()));
        }
        Term::Literal(l) => write_literal(out, l),
        Term::Triple(t) => {
            out.push_str("<<( ");
            write_term_mapped(out, t.subject(), name);
            out.push(' ');
            write_iri(out, t.predicate().as_str());
            out.push(' ');
            write_term_mapped(out, t.object(), name);
            out.push_str(" )>>");
        }
    }
}

/// Appends the canonical N-Quads line of `q` with blank node labels replaced by `name`.
pub(crate) fn write_quad_mapped(out: &mut String, q: &Quad, name: &dyn Fn(&Arc<str>) -> String) {
    write_term_mapped(out, &q.subject, name);
    out.push(' ');
    write_iri(out, q.predicate.as_str());
    out.push(' ');
    write_term_mapped(out, &q.object, name);
    if let Some(g) = &q.graph {
        out.push(' ');
        write_term_mapped(out, g, name);
    }
    out.push_str(" .\n");
}

/// Temporary identifier issuer (prefix `b`): issued identifiers in issuance order.
#[derive(Clone, Default)]
struct TempIssuer {
    issued: Vec<usize>,
    index: HashMap<usize, usize>,
}

impl TempIssuer {
    fn get(&self, n: usize) -> Option<usize> {
        self.index.get(&n).copied()
    }

    fn issue(&mut self, n: usize) -> usize {
        let next = self.issued.len();
        let id = *self.index.entry(n).or_insert(next);
        if id == next {
            self.issued.push(n);
        }
        id
    }
}

/// The result of labelling: input labels and canonical numbers (`c14n<k>`).
pub(crate) struct Labeling {
    /// Input label of each blank node, in order of first occurrence.
    pub(crate) labels: Vec<Arc<str>>,
    /// Canonical number of each blank node.
    pub(crate) canonical: Vec<usize>,
    /// Blank nodes in the order canonical identifiers were issued.
    pub(crate) order: Vec<usize>,
}

impl Labeling {
    /// The labelling of quads with one blank node, which nothing has to be told apart from.
    pub(crate) fn single(label: Arc<str>) -> Labeling {
        Labeling {
            labels: vec![label],
            canonical: vec![0],
            order: vec![0],
        }
    }

    /// The canonical N-Quads document of `quads` under this labeling (lines sorted).
    pub(crate) fn nquads(&self, quads: &[&Quad]) -> String {
        let index: HashMap<&Arc<str>, usize> = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, l)| (l, i))
            .collect();
        let name = |l: &Arc<str>| format!("c14n{}", self.canonical[index[l]]);
        let mut lines: Vec<String> = quads
            .iter()
            .map(|q| {
                cancel::poll();
                let mut line = String::new();
                write_quad_mapped(&mut line, q, &name);
                line
            })
            .collect();
        cancel::sort(&mut lines);
        lines.dedup();
        lines.concat()
    }
}

struct State<'q> {
    quads: &'q [&'q Quad],
    hash: HashAlgorithm,
    labels: Vec<Arc<str>>,
    /// Quads mentioning each blank node.
    mentions: Vec<Vec<usize>>,
    /// Blank node occurrences of each quad.
    occurrences: Vec<Vec<Occurrence>>,
    first_degree: Vec<String>,
    canonical: Vec<Option<usize>>,
    order: Vec<usize>,
    /// See [`State::shapes`].
    shapes: OnceCell<Vec<usize>>,
}

/// One activation of Hash N-Degree Quads on the explicit stack.
struct Frame {
    issuer: TempIssuer,
    /// Related hashes in code point order with their blank nodes (sorted).
    groups: Vec<(String, Vec<usize>)>,
    group: usize,
    data: String,
    in_group: bool,
    /// Whether the current group has a single permutation (its issuer copy is the frame's
    /// issuer itself, as it would be chosen anyway).
    single: bool,
    perm: Vec<usize>,
    chosen: Option<(String, TempIssuer)>,
    /// The numbered quads of the chosen permutation, once another one had the same path.
    chosen_quads: Option<Vec<usize>>,
    copy: TempIssuer,
    path: String,
    recursion: Vec<usize>,
    next: usize,
    skipped: bool,
}

impl<'q> State<'q> {
    fn new(quads: &'q [&'q Quad], hash: HashAlgorithm) -> State<'q> {
        let mut index: HashMap<Arc<str>, usize> = HashMap::new();
        let mut labels = Vec::new();
        let mut mentions: Vec<Vec<usize>> = Vec::new();
        let mut occurrences = Vec::with_capacity(quads.len());
        for (qi, q) in quads.iter().enumerate() {
            cancel::poll();
            let mut occ = Vec::new();
            for_each_blank(q, |position, predicates, label| {
                let node = *index.entry(label.clone()).or_insert_with(|| {
                    labels.push(label.clone());
                    mentions.push(Vec::new());
                    labels.len() - 1
                });
                if mentions[node].last() != Some(&qi) {
                    mentions[node].push(qi);
                }
                occ.push(Occurrence {
                    position: position.to_string(),
                    predicates: if position == "g" {
                        String::new()
                    } else {
                        predicates.to_string()
                    },
                    node,
                });
            });
            occurrences.push(occ);
        }
        let n = labels.len();
        State {
            quads,
            hash,
            labels,
            mentions,
            occurrences,
            first_degree: Vec::with_capacity(n),
            canonical: vec![None; n],
            order: Vec::with_capacity(n),
            shapes: OnceCell::new(),
        }
    }

    fn issue_canonical(&mut self, n: usize) {
        if self.canonical[n].is_none() {
            self.canonical[n] = Some(self.order.len());
            self.order.push(n);
        }
    }

    /// Hash First Degree Quads.
    fn first_degree_hash(&self, n: usize) -> String {
        let me = &self.labels[n];
        let name = |l: &Arc<str>| if l == me { "a" } else { "z" }.to_string();
        let mut lines: Vec<String> = self.mentions[n]
            .iter()
            .map(|&qi| {
                cancel::poll();
                let mut line = String::new();
                write_quad_mapped(&mut line, self.quads[qi], &name);
                line
            })
            .collect();
        cancel::sort(&mut lines);
        self.hash.hex(lines.concat().as_bytes())
    }

    /// Hash Related Blank Node.
    fn related_hash(&self, occ: &Occurrence, issuer: &TempIssuer) -> String {
        let mut input = String::with_capacity(occ.predicates.len() + 80);
        input.push_str(&occ.position);
        input.push_str(&occ.predicates);
        if let Some(c) = self.canonical[occ.node] {
            input.push_str("_:c14n");
            input.push_str(&c.to_string());
        } else if let Some(b) = issuer.get(occ.node) {
            input.push_str("_:b");
            input.push_str(&b.to_string());
        } else {
            input.push_str(&self.first_degree[occ.node]);
        }
        self.hash.hex(input.as_bytes())
    }

    /// The rank of each quad's text without its blank node labels among all these texts.
    fn shapes(&self) -> &[usize] {
        self.shapes.get_or_init(|| {
            let texts: Vec<String> = self
                .quads
                .iter()
                .map(|q| {
                    cancel::poll();
                    let mut text = String::new();
                    write_quad_mapped(&mut text, q, &|_| String::new());
                    text
                })
                .collect();
            let mut sorted: Vec<&String> = texts.iter().collect();
            cancel::sort(&mut sorted);
            sorted.dedup();
            texts
                .iter()
                .map(|text| {
                    cancel::poll();
                    sorted.binary_search(&text).expect("every text is there")
                })
                .collect()
        })
    }

    /// The quads that mention a node `issuer` has numbered from `first` on, sorted, each as its
    /// shape and the numbers of its blank nodes. All of these must be numbered. Charges one unit
    /// per blank node in the quads.
    fn numbered_quads(
        &self,
        issuer: &TempIssuer,
        first: usize,
        budget: &mut Budget,
    ) -> Result<Vec<usize>> {
        let shapes = self.shapes();
        let mut quads = Vec::new();
        for &node in &issuer.issued[first..] {
            for &qi in &self.mentions[node] {
                let occurrences = &self.occurrences[qi];
                budget.charge(occurrences.len() as u64)?;
                let numbers: Vec<usize> = occurrences
                    .iter()
                    .map(|occ| {
                        self.canonical[occ.node].unwrap_or_else(|| {
                            self.order.len() + issuer.get(occ.node).expect("a numbered node")
                        })
                    })
                    .collect();
                quads.push((shapes[qi], numbers));
            }
        }
        cancel::sort(&mut quads);
        quads.dedup();
        let mut all = Vec::with_capacity(quads.len() * 3);
        for (shape, numbers) in quads {
            all.push(shape);
            all.extend(numbers);
        }
        Ok(all)
    }

    /// Starts Hash N-Degree Quads for `id` with `issuer` (steps 1–3). Charges one unit for the
    /// call and one per related blank node hashed.
    fn frame(&self, id: usize, issuer: TempIssuer, budget: &mut Budget) -> Result<Frame> {
        let related: usize = self.mentions[id]
            .iter()
            .map(|&qi| self.occurrences[qi].len())
            .sum();
        budget.charge(1 + related as u64)?;
        let mut hn: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for &qi in &self.mentions[id] {
            for occ in &self.occurrences[qi] {
                if occ.node != id {
                    hn.entry(self.related_hash(occ, &issuer))
                        .or_default()
                        .push(occ.node);
                }
            }
        }
        let groups = hn
            .into_iter()
            .map(|(h, mut nodes)| {
                nodes.sort_unstable();
                (h, nodes)
            })
            .collect();
        Ok(Frame {
            issuer,
            groups,
            group: 0,
            data: String::new(),
            in_group: false,
            single: false,
            perm: Vec::new(),
            chosen: None,
            chosen_quads: None,
            copy: TempIssuer::default(),
            path: String::new(),
            recursion: Vec::new(),
            next: 0,
            skipped: false,
        })
    }

    /// Whether `path` can no longer beat the chosen path (step 5.4.4.3 / 5.4.5.5).
    fn pruned(path: &str, chosen: &Option<(String, TempIssuer)>) -> bool {
        chosen
            .as_ref()
            .is_some_and(|(c, _)| path.len() >= c.len() && path > c.as_str())
    }

    /// Steps 5.4.1–5.4.4 for the current permutation. Charges one unit for the permutation, one
    /// per node in it and one per identifier of the issuer it copies (a group with a single
    /// permutation uses the frame's issuer, which its result replaces anyway).
    fn begin_permutation(&self, f: &mut Frame, budget: &mut Budget) -> Result<()> {
        if f.single {
            budget.charge(1 + f.perm.len() as u64)?;
            f.copy = std::mem::take(&mut f.issuer);
        } else {
            budget.charge(1 + f.issuer.issued.len() as u64 + f.perm.len() as u64)?;
            f.copy = f.issuer.clone();
        }
        f.path.clear();
        f.recursion.clear();
        f.next = 0;
        f.skipped = false;
        for &r in &f.perm {
            if let Some(c) = self.canonical[r] {
                f.path.push_str("_:c14n");
                f.path.push_str(&c.to_string());
            } else {
                if f.copy.get(r).is_none() {
                    f.recursion.push(r);
                }
                let b = f.copy.issue(r);
                f.path.push_str("_:b");
                f.path.push_str(&b.to_string());
            }
            if Self::pruned(&f.path, &f.chosen) {
                f.skipped = true;
                return Ok(());
            }
        }
        Ok(())
    }

    /// Hash N-Degree Quads for `id` with `issuer`: the hash and the issuer that produced it.
    fn n_degree(
        &self,
        id: usize,
        issuer: TempIssuer,
        budget: &mut Budget,
    ) -> Result<(String, TempIssuer)> {
        let mut stack = vec![self.frame(id, issuer, budget)?];
        let mut returned: Option<(String, TempIssuer)> = None;
        loop {
            let depth = stack.len();
            let f = stack.last_mut().expect("nonempty stack");
            cancel::poll_by(1 + f.path.len() / 1024);
            if let Some((hash, child_issuer)) = returned.take() {
                // Step 5.4.5: continue after the recursive call for recursion[next].
                let r = f.recursion[f.next];
                f.copy = child_issuer;
                let b = f.copy.issue(r);
                f.path.push_str("_:b");
                f.path.push_str(&b.to_string());
                f.path.push('<');
                f.path.push_str(&hash);
                f.path.push('>');
                f.next += 1;
                if Self::pruned(&f.path, &f.chosen) {
                    f.skipped = true;
                }
                continue;
            }
            if !f.in_group {
                if f.group == f.groups.len() {
                    let done = stack.pop().expect("nonempty stack");
                    let hash = self.hash.hex(done.data.as_bytes());
                    if stack.is_empty() {
                        return Ok((hash, done.issuer));
                    }
                    returned = Some((hash, done.issuer));
                    continue;
                }
                let (h, nodes) = &f.groups[f.group];
                f.data.push_str(h);
                f.perm = nodes.clone();
                f.single = f.perm.windows(2).all(|w| w[0] == w[1]);
                f.chosen = None;
                f.in_group = true;
                self.begin_permutation(f, budget)?;
                continue;
            }
            if !f.skipped && f.next < f.recursion.len() {
                if depth >= MAX_DEPTH {
                    return Err(Error::LimitExceeded(format!(
                        "RDFC-1.0 canonicalization needs more than {MAX_DEPTH} nested Hash \
                         N-Degree Quads steps"
                    )));
                }
                // The issuer copy goes to the child: step 5.4.5.4 replaces it with the child's.
                let r = f.recursion[f.next];
                let child = self.frame(r, std::mem::take(&mut f.copy), budget)?;
                stack.push(child);
                continue;
            }
            // The permutation is complete (or pruned): step 5.4.6, then the next permutation.
            if !f.skipped && f.chosen.as_ref().is_none_or(|(c, _)| f.path < *c) {
                f.chosen = Some((std::mem::take(&mut f.path), std::mem::take(&mut f.copy)));
                f.chosen_quads = None;
            } else if !f.skipped
                && let Some((path, issuer)) = &mut f.chosen
                && f.path == *path
            {
                let first = f.issuer.issued.len();
                let quads = self.numbered_quads(&f.copy, first, budget)?;
                let chosen = match f.chosen_quads.take() {
                    Some(chosen) => chosen,
                    None => self.numbered_quads(issuer, first, budget)?,
                };
                if quads < chosen {
                    *issuer = std::mem::take(&mut f.copy);
                    f.chosen_quads = Some(quads);
                } else {
                    f.chosen_quads = Some(chosen);
                }
            }
            if next_permutation(&mut f.perm) {
                self.begin_permutation(f, budget)?;
            } else {
                let (path, issuer) = f
                    .chosen
                    .take()
                    .expect("the first permutation is never pruned");
                f.data.push_str(&path);
                f.issuer = issuer;
                f.group += 1;
                f.in_group = false;
            }
        }
    }
    fn run(mut self, budget: &mut Budget) -> Result<Labeling> {
        let n = self.labels.len();
        for b in 0..n {
            let h = self.first_degree_hash(b);
            self.first_degree.push(h);
        }
        let mut by_hash: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (b, h) in self.first_degree.iter().enumerate() {
            by_hash.entry(h.as_str()).or_default().push(b);
        }
        let mut shared = Vec::new();
        let mut unique = Vec::new();
        for nodes in by_hash.into_values() {
            if nodes.len() == 1 {
                unique.push(nodes[0]);
            } else {
                shared.push(nodes);
            }
        }
        for b in unique {
            self.issue_canonical(b);
        }
        for nodes in shared {
            let mut paths = Vec::new();
            for &b in &nodes {
                if self.canonical[b].is_some() {
                    continue;
                }
                let mut issuer = TempIssuer::default();
                issuer.issue(b);
                paths.push(self.n_degree(b, issuer, budget)?);
            }
            paths.sort_by(|a, b| a.0.cmp(&b.0));
            let mut ranked = Vec::with_capacity(paths.len());
            for equal in paths.chunk_by(|a, b| a.0 == b.0) {
                let begin = ranked.len();
                for (_, issuer) in equal {
                    let quads = if equal.len() > 1 {
                        self.numbered_quads(issuer, 0, budget)?
                    } else {
                        Vec::new()
                    };
                    ranked.push((quads, issuer));
                }
                cancel::stable_sort_by(&mut ranked[begin..], |a, b| a.0.cmp(&b.0));
            }
            for (_, issuer) in ranked {
                for &b in &issuer.issued {
                    self.issue_canonical(b);
                }
            }
        }
        Ok(Labeling {
            canonical: self
                .canonical
                .iter()
                .map(|c| c.expect("every node labelled"))
                .collect(),
            labels: self.labels,
            order: self.order,
        })
    }
}

/// Lexicographic next permutation in place; `false` after the last one.
fn next_permutation(v: &mut [usize]) -> bool {
    if v.len() < 2 {
        return false;
    }
    let mut i = v.len() - 1;
    while i > 0 && v[i - 1] >= v[i] {
        i -= 1;
    }
    if i == 0 {
        return false;
    }
    let mut j = v.len() - 1;
    while v[j] <= v[i - 1] {
        j -= 1;
    }
    v.swap(i - 1, j);
    v[i..].reverse();
    true
}

/// Canonically labels the blank nodes of `quads` (a set: no duplicates).
pub(crate) fn label(quads: &[&Quad], hash: HashAlgorithm, budget: &mut Budget) -> Result<Labeling> {
    State::new(quads, hash).run(budget)
}

/// Number of distinct blank nodes in `quads`.
pub(crate) fn count_blank_nodes<'q>(quads: impl IntoIterator<Item = &'q Quad>) -> usize {
    let mut seen = std::collections::HashSet::new();
    for q in quads {
        cancel::poll();
        for_each_blank(q, |_, _, l| {
            seen.insert(l.clone());
        });
    }
    seen.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permutations_are_lexicographic() {
        let mut v = vec![1, 2, 3];
        let mut all = vec![v.clone()];
        while next_permutation(&mut v) {
            all.push(v.clone());
        }
        assert_eq!(all.len(), 6);
        assert_eq!(all[5], vec![3, 2, 1]);
        let mut d = vec![1, 1, 2];
        let mut n = 1;
        while next_permutation(&mut d) {
            n += 1;
        }
        assert_eq!(n, 3);
    }
}
