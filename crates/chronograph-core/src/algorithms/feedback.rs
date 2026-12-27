//! Feedback arc sets: arcs whose removal leaves a directed graph acyclic, by the Eades–Lin–Smyth
//! heuristic or exactly by dynamic programming over node subsets.

use super::components::tarjan;
use super::{Edge, require_directed, to_edge};
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A feedback arc set: arcs whose removal makes the directed graph acyclic, sorted. Every
/// self-loop belongs to it; other arcs only within strongly connected components. With
/// `exact`, a minimum one (total weight if `weighted`, otherwise arc count) by dynamic
/// programming over the orderings of each component (`O(2^k k^2)`; `InvalidArgument` for a
/// component of more than 20 nodes). Otherwise the Eades–Lin–Smyth heuristic: repeatedly
/// move sinks to the end and sources to the front of an ordering, else the node of largest
/// out-weight minus in-weight to the front (ties by ID), then take the arcs pointing backward.
pub fn feedback_arc_set(snapshot: &Snapshot, weighted: bool, exact: bool) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let n = g.n();
    let w = |x: u64| -> i128 { if weighted { i128::from(x) } else { 1 } };
    let mut comp = vec![usize::MAX; n];
    let comps = tarjan(&g);
    for (i, c) in comps.iter().enumerate() {
        for &v in c {
            comp[v] = i;
        }
    }
    let mut arcs: Vec<Edge> = Vec::new();
    for v in 0..n {
        if g.has_self_loop(v) {
            arcs.push(to_edge(&g, v, v));
        }
    }
    for c in &comps {
        if c.len() < 2 {
            continue;
        }
        let k = c.len();
        let mut local = std::collections::HashMap::with_capacity(k);
        let mut members = c.clone();
        members.sort_unstable();
        for (i, &v) in members.iter().enumerate() {
            local.insert(v, i);
        }
        // Arc weights inside the component, without self-loops.
        let mut out: Vec<Vec<(usize, i128)>> = vec![Vec::new(); k];
        for (i, &v) in members.iter().enumerate() {
            for (&u, &x) in g.out(v).iter().zip(g.out_w(v)) {
                let u = u as usize;
                if u != v && comp[u] == comp[v] {
                    out[i].push((local[&u], w(x)));
                }
            }
        }
        let order: Vec<usize> = if exact {
            exact_order(&out, k)?
        } else {
            els_order(&out, k)
        };
        let mut position = vec![0usize; k];
        for (p, &i) in order.iter().enumerate() {
            position[i] = p;
        }
        for i in 0..k {
            g.tick();
            for &(j, _) in &out[i] {
                if position[i] > position[j] {
                    arcs.push(to_edge(&g, members[i], members[j]));
                }
            }
        }
    }
    cancel::sort(&mut arcs);
    Ok(arcs)
}

/// The Eades–Lin–Smyth ordering of one component.
fn els_order(out: &[Vec<(usize, i128)>], k: usize) -> Vec<usize> {
    let ticker = Ticker::new();
    let mut inc: Vec<Vec<(usize, i128)>> = vec![Vec::new(); k];
    for (i, list) in out.iter().enumerate() {
        ticker.tick_by(1 + list.len() / 4);
        for &(j, x) in list {
            inc[j].push((i, x));
        }
    }
    let mut alive = vec![true; k];
    let mut outdeg: Vec<usize> = out.iter().map(Vec::len).collect();
    let mut indeg: Vec<usize> = inc.iter().map(Vec::len).collect();
    let mut delta: Vec<i128> = (0..k)
        .map(|i| {
            ticker.tick();
            out[i].iter().map(|&(_, x)| x).sum::<i128>()
                - inc[i].iter().map(|&(_, x)| x).sum::<i128>()
        })
        .collect();
    let (mut front, mut back) = (Vec::with_capacity(k), Vec::with_capacity(k));
    let mut left = k;
    let remove = |v: usize,
                  alive: &mut Vec<bool>,
                  outdeg: &mut Vec<usize>,
                  indeg: &mut Vec<usize>,
                  delta: &mut Vec<i128>| {
        ticker.tick_by(1 + (out[v].len() + inc[v].len()) / 32);
        alive[v] = false;
        for &(j, x) in &out[v] {
            if alive[j] {
                indeg[j] -= 1;
                delta[j] += x;
            }
        }
        for &(j, x) in &inc[v] {
            if alive[j] {
                outdeg[j] -= 1;
                delta[j] -= x;
            }
        }
    };
    while left > 0 {
        let mut progressed = true;
        while progressed {
            ticker.tick_by(1 + k / 32);
            progressed = false;
            for v in 0..k {
                if alive[v] && outdeg[v] == 0 {
                    remove(v, &mut alive, &mut outdeg, &mut indeg, &mut delta);
                    back.push(v);
                    left -= 1;
                    progressed = true;
                }
            }
            for v in 0..k {
                if alive[v] && indeg[v] == 0 {
                    remove(v, &mut alive, &mut outdeg, &mut indeg, &mut delta);
                    front.push(v);
                    left -= 1;
                    progressed = true;
                }
            }
        }
        if left == 0 {
            break;
        }
        let v = (0..k)
            .filter(|&v| alive[v])
            .max_by(|&a, &b| delta[a].cmp(&delta[b]).then(b.cmp(&a)))
            .expect("a node remains");
        remove(v, &mut alive, &mut outdeg, &mut indeg, &mut delta);
        front.push(v);
        left -= 1;
    }
    back.reverse();
    front.extend(back);
    front
}

/// An ordering of one component with the least total backward weight.
fn exact_order(out: &[Vec<(usize, i128)>], k: usize) -> Result<Vec<usize>> {
    let ticker = Ticker::new();
    if k > 20 {
        return Err(Error::InvalidArgument(format!(
            "the exact feedback arc set supports components of at most 20 nodes, got {k}"
        )));
    }
    let full = (1usize << k) - 1;
    let mut cost = vec![i128::MAX; 1 << k];
    let mut last = vec![u8::MAX; 1 << k];
    cost[0] = 0;
    for s in 0..full {
        if cost[s] == i128::MAX {
            continue;
        }
        for v in 0..k {
            if s & (1 << v) != 0 {
                continue;
            }
            ticker.tick();
            // Arcs from v to nodes placed before it point backward.
            let back: i128 = out[v]
                .iter()
                .filter(|&&(j, _)| s & (1 << j) != 0)
                .map(|&(_, x)| x)
                .sum();
            let next = s | (1 << v);
            let c = cost[s] + back;
            if c < cost[next] {
                cost[next] = c;
                last[next] = v as u8;
            }
        }
    }
    let mut order = Vec::with_capacity(k);
    let mut s = full;
    while s != 0 {
        let v = last[s] as usize;
        order.push(v);
        s &= !(1 << v);
    }
    order.reverse();
    Ok(order)
}
