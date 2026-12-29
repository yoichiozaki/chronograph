//! Which focus nodes a change of the data graph can affect.
//!
//! Validating a focus node against a shape reads the data graph only along the shape's paths
//! and the paths of the shapes it refers to: the access automaton of the compiled shapes has a
//! state for every position of these paths, and at a node in a state the evaluation reads the
//! triples of the transitions leaving the state plus the [`Reads`] of the state. A changed
//! triple can therefore change a result only if the focus node's walk reaches the triple's
//! subject (or object, for an inverse step) in a state that reads it, in the version before or
//! after the change. Take such a walk and the first changed triple on it: the walk up to that
//! triple uses unchanged triples only, so it exists in both versions, and that triple is read
//! where the walk reaches it. Every changed triple is a seed at the (node, state) pairs that read
//! it, so a backward search from the seeds through the reversed automaton on the target version
//! alone finds every affected focus node. (Membership in targets and the class hierarchy are
//! handled separately.)
//!
//! The queries of SHACL-SPARQL are part of the automaton: a state for every variable that triple
//! patterns connect to a pre-bound one (see [`prebound::Reads`]). A pattern without such a
//! connection reads its triples anywhere, so a change of one concerns every focus node that leads
//! to the query.
//!
//! [`Reads`]: super::shapes::Reads
//! [`prebound::Reads`]: crate::sparql::prebound::Reads

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::data::Data;
use super::path::Step;
use super::shapes::{Compiled, Pattern};

/// The reversed access automaton and the states that read each kind of triple.
pub(crate) struct Index {
    /// Transitions into each state: `(step, source state)`.
    rev: Vec<Vec<(Step, u32)>>,
    /// States whose evaluation reads the triples `(x, p, ?)` of their node `x`.
    fwd: HashMap<Arc<str>, Vec<u32>>,
    /// States whose evaluation reads the triples `(?, p, x)` of their node `x`.
    inv: HashMap<Arc<str>, Vec<u32>>,
    /// States that read the `rdf:type` triples of their node.
    types: Vec<u32>,
    /// States that read every triple of their node.
    all_out: Vec<u32>,
    /// States that read every triple with their node as the object.
    all_in: Vec<u32>,
    /// Triples read wherever they are, and the root shapes (indexes into `Compiled::roots`) whose
    /// validation reads them.
    anywhere: Vec<(Pattern, Vec<usize>)>,
    /// Root shapes (indexes into `Compiled::roots`) by entry state.
    roots: HashMap<u32, Vec<usize>>,
}

impl Index {
    pub(crate) fn new(c: &Compiled) -> Index {
        let n = c.access.out.len();
        let mut ix = Index {
            rev: vec![Vec::new(); n],
            fwd: HashMap::new(),
            inv: HashMap::new(),
            types: Vec::new(),
            all_out: Vec::new(),
            all_in: Vec::new(),
            anywhere: Vec::new(),
            roots: HashMap::new(),
        };
        for (q, transitions) in c.access.out.iter().enumerate() {
            let q = q as u32;
            for (step, r) in transitions {
                ix.rev[*r as usize].push((step.clone(), q));
                match step {
                    Step::Fwd(p) => ix.fwd.entry(p.clone()).or_default().push(q),
                    Step::Inv(p) => ix.inv.entry(p.clone()).or_default().push(q),
                    Step::Eps => {}
                }
            }
        }
        for (q, reads) in c.reads.iter().enumerate() {
            let q = q as u32;
            if reads.types {
                ix.types.push(q);
            }
            if reads.all_out {
                ix.all_out.push(q);
            }
            if reads.all_in {
                ix.all_in.push(q);
            }
            for p in &reads.out {
                ix.fwd.entry(p.clone()).or_default().push(q);
            }
        }
        for v in ix.fwd.values_mut().chain(ix.inv.values_mut()) {
            v.sort_unstable();
            v.dedup();
        }
        for (i, &root) in c.roots.iter().enumerate() {
            let entry = c.shapes[root as usize].entry;
            ix.roots.entry(entry).or_default().push(i);
        }
        for (q, reads) in c.reads.iter().enumerate() {
            if !reads.anywhere.is_empty() {
                let roots = ix.roots_of(q as u32);
                let patterns = reads.anywhere.iter().cloned();
                ix.anywhere.extend(patterns.map(|p| (p, roots.clone())));
            }
        }
        ix
    }

    /// The root shapes whose validation can get to state `q`.
    fn roots_of(&self, q: u32) -> Vec<usize> {
        let mut seen: HashSet<u32> = HashSet::from([q]);
        let mut stack = vec![q];
        let mut out = Vec::new();
        while let Some(q) = stack.pop() {
            out.extend(self.roots.get(&q).into_iter().flatten());
            let sources = self.rev[q as usize].iter().map(|(_, r)| *r);
            stack.extend(sources.filter(|r| seen.insert(*r)));
        }
        out
    }

    /// The root shapes for which it does not matter where the triple `(s, p, o)` is: every focus
    /// node can depend on it.
    pub(crate) fn roots_reading<'a>(
        &'a self,
        s: &'a str,
        p: &'a str,
        o: &'a str,
    ) -> impl Iterator<Item = usize> + 'a {
        let matches = move |pattern: &Pattern| {
            let terms = pattern.iter().zip([s, p, o]);
            terms
                .into_iter()
                .all(|(t, x)| t.as_deref().is_none_or(|t| t == x))
        };
        let read = self.anywhere.iter().filter(move |(p, _)| matches(p));
        read.flat_map(|(_, roots)| roots.iter().copied())
    }

    /// The (node, state) pairs at which a validation reads the triple `(s, p, o)`; `types` says
    /// whether it is one of those that make `s` an instance of a class that a shape asks for.
    pub(crate) fn seeds(
        &self,
        s: &Arc<str>,
        p: &str,
        o: &Arc<str>,
        types: bool,
        out: &mut Vec<(Arc<str>, u32)>,
    ) {
        for &q in self.fwd.get(p).map_or(&[][..], Vec::as_slice) {
            out.push((s.clone(), q));
        }
        for &q in self.inv.get(p).map_or(&[][..], Vec::as_slice) {
            out.push((o.clone(), q));
        }
        if types {
            out.extend(self.types.iter().map(|&q| (s.clone(), q)));
        }
        out.extend(self.all_out.iter().map(|&q| (s.clone(), q)));
        out.extend(self.all_in.iter().map(|&q| (o.clone(), q)));
    }
}

/// What a search found and spent.
#[derive(Default)]
pub(crate) struct Found {
    /// `(root index, focus node)` pairs that reach a seed.
    pub(crate) pairs: BTreeSet<(usize, Arc<str>)>,
    /// (node, state) pairs visited.
    pub(crate) steps: u64,
}

/// Searches backwards from `seeds` on one version of the data graph, adding the root shapes'
/// focus nodes that reach a seed to `found`. Stops (returning `false`) as soon as `work` exceeds
/// `limit`, also among the neighbours of a node.
pub(crate) fn search(
    ix: &Index,
    data: &Data<'_>,
    seeds: &[(Arc<str>, u32)],
    found: &mut Found,
    work: &mut u64,
    limit: u64,
) -> bool {
    let mut seen: HashSet<(Arc<str>, u32)> = HashSet::new();
    let mut queue: VecDeque<(Arc<str>, u32)> = VecDeque::new();
    for seed in seeds {
        if seen.insert(seed.clone()) {
            queue.push_back(seed.clone());
        }
    }
    while let Some((x, q)) = queue.pop_front() {
        crate::cancel::poll();
        found.steps += 1;
        *work += 1;
        if let Some(roots) = ix.roots.get(&q) {
            for &r in roots {
                found.pairs.insert((r, x.clone()));
            }
        }
        for (step, r) in &ix.rev[q as usize] {
            if *work > limit {
                return false;
            }
            let previous = match step {
                Step::Eps => vec![x.clone()],
                // r --p--> q: the subjects y of (y, p, x).
                Step::Fwd(p) => data.subjects_within(&x, p, work, limit),
                // r --^p--> q: the objects y of (x, p, y).
                Step::Inv(p) => data.objects_within(&x, p, work, limit),
            };
            for y in previous {
                if seen.insert((y.clone(), *r)) {
                    queue.push_back((y, *r));
                }
            }
        }
        if *work > limit {
            return false;
        }
    }
    true
}
