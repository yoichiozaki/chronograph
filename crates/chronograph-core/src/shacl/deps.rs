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
//! [`Reads`]: super::shapes::Reads

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::data::Data;
use super::path::Step;
use super::shapes::Compiled;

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
        ix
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
/// focus nodes that reach a seed to `found`. Stops (returning `false`) once `work` exceeds
/// `limit`.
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
            let previous = match step {
                Step::Eps => vec![x.clone()],
                // r --p--> q: the subjects y of (y, p, x).
                Step::Fwd(p) => data.subjects(&x, p, work),
                // r --^p--> q: the objects y of (x, p, y).
                Step::Inv(p) => data.objects(&x, p, work),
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
