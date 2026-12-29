//! Maximal cliques, one at a time.

use std::sync::Arc;

use super::super::cliques::{bucket_degeneracy_order, intersect, intersection_size};
use super::Neighbors;
use crate::cancel::Ticker;

/// The neighbors of every node of an undirected graph without the node itself, sorted: where [`Cliques`]
/// looks.
#[derive(Clone, Debug)]
pub struct CliqueSearch {
    lists: Arc<Vec<Vec<usize>>>,
}

impl CliqueSearch {
    /// `O(n + m log n)`.
    pub fn new(g: Neighbors<'_>) -> CliqueSearch {
        let ticker = Ticker::new();
        let list = |v: usize| {
            ticker.tick_by(1 + g.of(v).len());
            let others = g.of(v).iter().map(|&u| u as usize);
            let mut list: Vec<usize> = others.filter(|&u| u != v).collect();
            list.sort_unstable();
            list
        };
        CliqueSearch {
            lists: Arc::new((0..g.node_count()).map(list).collect()),
        }
    }

    /// All maximal cliques. A node without neighbors is one of its own.
    pub fn all(&self) -> Cliques {
        let order = bucket_degeneracy_order(&self.lists);
        let mut rank = vec![0; order.len()];
        for (i, &v) in order.iter().enumerate() {
            rank[v] = i;
        }
        Cliques {
            order,
            rank,
            ..self.none()
        }
    }

    /// The maximal cliques that contain `nodes`, which come first in each. None if these are no clique.
    pub fn with(&self, nodes: &[usize]) -> Option<Cliques> {
        let ticker = Ticker::new();
        let mut common: Option<Vec<usize>> = None;
        for (i, &v) in nodes.iter().enumerate() {
            let own = self.lists.get(v)?;
            if nodes[..i].iter().any(|u| own.binary_search(u).is_err()) {
                return None;
            }
            common = Some(match common {
                None => own.clone(),
                Some(common) => intersect(&common, own, &ticker),
            });
        }
        let Some(common) = common else {
            return Some(self.all());
        };
        let mut cliques = self.none();
        if common.is_empty() {
            cliques.whole = Some(nodes.to_vec());
        } else {
            cliques.clique = nodes.to_vec();
            cliques.branch(common, Vec::new(), &ticker);
        }
        Some(cliques)
    }

    fn none(&self) -> Cliques {
        Cliques {
            lists: self.lists.clone(),
            order: Vec::new(),
            rank: Vec::new(),
            begun: 0,
            clique: Vec::new(),
            stack: Vec::new(),
            whole: None,
        }
    }
}

/// Maximal cliques of an undirected graph. There can be exponentially many, and each is found when it is asked
/// for.
///
/// NetworkX finds them in the order of Python's sets, which is none. Here the order follows from the graph
/// (Bron and Kerbosch with the pivots of Tomita, from each node of a degeneracy order to the later ones).
#[derive(Debug)]
pub struct Cliques {
    lists: Arc<Vec<Vec<usize>>>,
    /// The nodes that begin a search each, and their places there.
    order: Vec<usize>,
    rank: Vec<usize>,
    begun: usize,
    /// What the cliques of the last branch have in common. Every branch but the first of a search has added a
    /// node.
    clique: Vec<usize>,
    stack: Vec<Branch>,
    /// The only clique, if it is known without a search.
    whole: Option<Vec<usize>>,
}

/// The ways to extend a clique.
#[derive(Debug)]
struct Branch {
    /// The neighbors of the whole clique: those with which cliques are still to be found, and the others.
    candidates: Vec<usize>,
    done: Vec<usize>,
    /// The candidates that begin a branch each, the next one last.
    next: Vec<usize>,
}

impl Iterator for Cliques {
    type Item = Vec<usize>;

    fn next(&mut self) -> Option<Vec<usize>> {
        if let Some(whole) = self.whole.take() {
            return Some(whole);
        }
        let ticker = Ticker::new();
        loop {
            let Some(branch) = self.stack.last_mut() else {
                let v = *self.order.get(self.begun)?;
                self.begun += 1;
                ticker.tick_by(1 + self.lists[v].len());
                let near = self.lists[v].iter().copied();
                let (later, earlier): (Vec<usize>, Vec<usize>) =
                    near.partition(|&u| self.rank[u] > self.rank[v]);
                if !later.is_empty() {
                    self.clique = vec![v];
                    self.branch(later, earlier, &ticker);
                } else if earlier.is_empty() {
                    return Some(vec![v]);
                }
                continue;
            };
            let Some(v) = branch.next.pop() else {
                self.stack.pop();
                self.clique.pop();
                continue;
            };
            let candidates = intersect(&branch.candidates, &self.lists[v], &ticker);
            let done = intersect(&branch.done, &self.lists[v], &ticker);
            if let Ok(i) = branch.candidates.binary_search(&v) {
                branch.candidates.remove(i);
            }
            if let Err(i) = branch.done.binary_search(&v) {
                branch.done.insert(i, v);
            }
            self.clique.push(v);
            if !candidates.is_empty() {
                self.branch(candidates, done, &ticker);
                continue;
            }
            let found = done.is_empty().then(|| self.clique.clone());
            self.clique.pop();
            if found.is_some() {
                return found;
            }
        }
    }
}

impl Cliques {
    /// Goes on with the cliques that some of `candidates` extend. Only those that are no neighbors of the pivot
    /// begin a branch: every other clique contains one of them.
    fn branch(&mut self, candidates: Vec<usize>, done: Vec<usize>, ticker: &Ticker) {
        let (mut pivot, mut most) = (candidates[0], None);
        for (i, &u) in candidates.iter().chain(&done).enumerate() {
            let covered = intersection_size(&candidates, &self.lists[u], ticker);
            if most.is_none_or(|most| covered > most) {
                (pivot, most) = (u, Some(covered));
            }
            if covered == candidates.len() - usize::from(i < candidates.len()) {
                break;
            }
        }
        let near = &self.lists[pivot];
        let next = candidates.iter().rev().copied();
        let next = next.filter(|v| near.binary_search(v).is_err()).collect();
        self.stack.push(Branch {
            candidates,
            done,
            next,
        });
    }
}
