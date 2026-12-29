//! Betweenness and other measures that take a search from every node.

use super::paths::Queue;
use super::search::Search;
use super::{Cost, NO_NODE, Neighbors, Total, read};
use crate::algorithms::parallel::{chunked, map_items, sum_parts};
use crate::cancel::Ticker;
use crate::error::Result;

/// What [`betweenness`] counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counted {
    /// For every node the paths between two others that go through it.
    Nodes,
    /// The same, and those that begin or end there.
    NodesAndEnds,
    /// For every entry of the lists the paths that go along it.
    Entries,
}

/// The sum over `sources` of the shares of shortest paths from there to every node (or to `targets`) that
/// go through a node or along an entry of the lists, not scaled in any way. Without costs, the shortest paths
/// are those with the fewest edges.
///
/// Two things are as in NetworkX and not as the definition has them. A path along an edge of cost 0 counts
/// or does not, depending on which end the search finds first. And with `targets`, the paths that go on
/// behind a node that is none of them are shared equally among the entries that lead there. Several threads
/// search. `O(n m)`, with costs `O(n (n + m) log n)`.
pub fn betweenness<C: Cost>(
    g: Neighbors<'_>,
    costs: Option<&[C]>,
    sources: &[u32],
    targets: Option<&[u32]>,
    counted: Counted,
) -> Result<Vec<f64>> {
    let nodes = |v: &u32| *v as usize;
    g.check(sources.iter().chain(targets.unwrap_or(&[])).map(nodes))?;
    if let Some(costs) = costs {
        g.check_costs(costs)?;
    }
    let ends = targets.map(|targets| {
        let mut ends = vec![false; g.node_count()];
        for &t in targets {
            ends[t as usize] = true;
        }
        ends
    });
    let size = match counted {
        Counted::Entries => g.entry_count(),
        Counted::Nodes | Counted::NodesAndEnds => g.node_count(),
    };
    let parts = chunked(
        sources.len(),
        sources.len() * (g.node_count() + g.entry_count()),
        || Paths::new(g),
        |paths, range| {
            let mut sum = vec![0.0; size];
            for &s in &sources[range] {
                match costs {
                    None => paths.count_hops(s),
                    Some(costs) => paths.count(costs, s),
                }
                paths.share(s, ends.as_deref(), counted, &mut sum);
            }
            sum
        },
    );
    Ok(sum_parts(size, parts))
}

/// The shortest paths from one source, counted. Used again for the next one.
struct Paths<'g> {
    g: Neighbors<'g>,
    /// The nodes in the order in which their distance became known.
    order: Vec<u32>,
    /// For every node the number of shortest paths to it, and the shares of those that go on to others.
    number: Vec<f64>,
    behind: Vec<f64>,
    /// For every node its last entry in a chain of those by which shortest paths come to it, and for
    /// every entry the one before it in its chain and the node that it belongs to.
    last: Vec<usize>,
    chain: Vec<(usize, u32)>,
    known: Vec<bool>,
    hops: Vec<u32>,
}

/// The end of a chain.
const END: usize = usize::MAX;

impl<'g> Paths<'g> {
    fn new(g: Neighbors<'g>) -> Self {
        let n = g.node_count();
        Paths {
            g,
            order: Vec::with_capacity(n),
            number: vec![0.0; n],
            behind: vec![0.0; n],
            last: vec![END; n],
            chain: vec![(END, NO_NODE); g.entry_count()],
            known: vec![false; n],
            hops: vec![NO_NODE; n],
        }
    }

    fn clear(&mut self) {
        for &v in &self.order {
            let v = v as usize;
            self.number[v] = 0.0;
            self.behind[v] = 0.0;
            self.last[v] = END;
            self.known[v] = false;
            self.hops[v] = NO_NODE;
        }
        self.order.clear();
    }

    fn link(&mut self, entry: usize, v: u32, w: u32) {
        self.chain[entry] = (self.last[w as usize], v);
        self.last[w as usize] = entry;
    }

    fn count_hops(&mut self, source: u32) {
        self.clear();
        let ticker = Ticker::new();
        self.number[source as usize] = 1.0;
        self.hops[source as usize] = 0;
        self.order.push(source);
        let mut head = 0;
        while let Some(&v) = self.order.get(head) {
            head += 1;
            let entries = self.g.entries(v as usize);
            read(&ticker, entries.len());
            let next = self.hops[v as usize] + 1;
            let number = self.number[v as usize];
            for (&w, entry) in self.g.of(v as usize).iter().zip(entries) {
                let there = &mut self.hops[w as usize];
                if *there == NO_NODE {
                    *there = next;
                    self.order.push(w);
                }
                if *there == next {
                    self.number[w as usize] += number;
                    self.link(entry, v, w);
                }
            }
        }
    }

    /// The method of NetworkX step by step: what it makes of edges of cost 0 follows from the order in
    /// which it looks at them.
    fn count<C: Cost>(&mut self, costs: &[C], source: u32) {
        self.clear();
        let ticker = Ticker::new();
        let zero = C::Sum::default();
        let mut best: Vec<Option<C::Sum>> = vec![None; self.g.node_count()];
        let mut queue = Queue::new();
        queue.push(zero, (source, source));
        best[source as usize] = Some(zero);
        self.number[source as usize] = 1.0;
        while let Some((distance, (from, v))) = queue.pop() {
            if std::mem::replace(&mut self.known[v as usize], true) {
                continue;
            }
            self.number[v as usize] += self.number[from as usize];
            self.order.push(v);
            let entries = self.g.entries(v as usize);
            read(&ticker, entries.len());
            let list = self.g.of(v as usize).iter();
            for ((&w, &cost), entry) in list.zip(&costs[entries.clone()]).zip(entries) {
                let there = cost.after(distance);
                let seen = best[w as usize];
                if !self.known[w as usize] && seen.is_none_or(|seen| there < seen) {
                    best[w as usize] = Some(there);
                    queue.push(there, (v, w));
                    self.number[w as usize] = 0.0;
                    self.last[w as usize] = END;
                    self.link(entry, v, w);
                } else if seen == Some(there) {
                    let number = self.number[v as usize];
                    self.number[w as usize] += number;
                    self.link(entry, v, w);
                }
            }
        }
    }

    /// Adds the shares of the paths from `source`, of which the last search has counted the numbers.
    fn share(&mut self, source: u32, ends: Option<&[bool]>, counted: Counted, sum: &mut [f64]) {
        let ticker = Ticker::new();
        if counted == Counted::NodesAndEnds {
            sum[source as usize] += (self.order.len() - 1) as f64;
        }
        for i in (0..self.order.len()).rev() {
            ticker.tick();
            let w = self.order[i] as usize;
            let entries = |chain: &[(usize, u32)]| {
                let next = |&entry: &usize| Some(chain[entry].0).filter(|&e| e != END);
                let last = Some(self.last[w]).filter(|&e| e != END);
                std::iter::successors(last, next).count()
            };
            let is_end = ends.is_none_or(|ends| ends[w]);
            // What goes on behind a node, of each path that comes to it or of each entry.
            let equal = counted == Counted::Entries && !is_end;
            let share = if equal {
                self.behind[w] / entries(&self.chain) as f64
            } else if is_end && (counted == Counted::Entries || w != source as usize) {
                (1.0 + self.behind[w]) / self.number[w]
            } else {
                self.behind[w] / self.number[w]
            };
            let mut entry = self.last[w];
            while entry != END {
                let (before, v) = self.chain[entry];
                let part = if equal {
                    share
                } else {
                    self.number[v as usize] * share
                };
                self.behind[v as usize] += part;
                if counted == Counted::Entries {
                    sum[entry] += part;
                }
                entry = before;
            }
            if w != source as usize {
                match counted {
                    Counted::Nodes => sum[w] += self.behind[w],
                    Counted::NodesAndEnds => sum[w] += self.behind[w] + 1.0,
                    Counted::Entries => {}
                }
            }
        }
    }
}

/// What the distances from one node add up to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reach<S> {
    /// How many nodes are reached, itself among them.
    pub nodes: usize,
    /// The sum of the distances.
    pub sum: S,
    /// The sum of the inverse distances, without the nodes at distance 0.
    pub inverse_sum: f64,
    /// The greatest distance.
    pub greatest: S,
}

/// What the numbers of hops from each of `sources` to the nodes that it reaches add up to. Several
/// threads search. `O(n m)`.
pub fn reach_by_hops(g: Neighbors<'_>, sources: &[u32]) -> Result<Vec<Reach<u64>>> {
    g.check(sources.iter().map(|&v| v as usize))?;
    Ok(map_items(
        sources.len(),
        sources.len() * (g.node_count() + g.entry_count()),
        || Search::new(g.node_count()),
        |search, i| {
            search.run(g, sources[i] as usize, None);
            let mut reach = Reach {
                nodes: 0,
                sum: 0,
                inverse_sum: 0.0,
                greatest: 0,
            };
            for (layer, hops) in search.layers().zip(0u64..) {
                reach.nodes += layer.len();
                reach.sum += hops * layer.len() as u64;
                reach.greatest = hops;
                if hops > 0 {
                    reach.inverse_sum += layer.len() as f64 / hops as f64;
                }
            }
            reach
        },
    ))
}

/// What the distances by `costs` from each of `sources` to the nodes that it reaches add up to. Several
/// threads search. Costs as for [`super::dijkstra`]. `O(n (n + m) log n)`.
pub fn reach_by_cost<C: Cost>(
    g: Neighbors<'_>,
    costs: &[C],
    sources: &[u32],
) -> Result<Vec<Reach<C::Sum>>> {
    g.check(sources.iter().map(|&v| v as usize))?;
    g.check_costs(costs)?;
    map_items(
        sources.len(),
        sources.len() * (g.node_count() + g.entry_count()),
        || (),
        |(), i| {
            let found = super::dijkstra(g, costs, &sources[i..=i], None, None)?;
            let zero = C::Sum::default();
            let mut reach = Reach {
                nodes: found.nodes.len(),
                sum: zero,
                inverse_sum: 0.0,
                greatest: zero,
            };
            for &distance in &found.distances {
                reach.sum = C::join(reach.sum, distance);
                if distance > reach.greatest {
                    reach.greatest = distance;
                }
                if distance != zero {
                    let distance: Total = distance.into();
                    reach.inverse_sum += 1.0 / distance.as_f64();
                }
            }
            Ok(reach)
        },
    )
    .into_iter()
    .collect()
}
