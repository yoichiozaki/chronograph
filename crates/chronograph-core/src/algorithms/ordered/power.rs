//! Iterations that spread values along the edges until they stay the same.
//!
//! The weight of an edge is asked for by its entry in the lists, so that the weights of a version need no
//! copy. Every function goes through the edges in the order of the lists and rounds as NetworkX does, up to the
//! last digits, and ends after the same number of rounds.

use super::{Neighbors, read};
use crate::cancel::Ticker;
use crate::error::{Error, Result};

/// How long an iteration goes on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rounds {
    /// The most rounds.
    pub most: usize,
    /// It ends when the changes of all values in a round add up to less than this.
    pub change: f64,
}

/// What [`pagerank`] starts from and where it jumps to: values for all nodes that add up to 1.
#[derive(Clone, Copy, Debug)]
pub struct Surfer<'a> {
    /// The chance to follow an edge.
    pub alpha: f64,
    /// Where it begins.
    pub start: &'a [f64],
    /// Where it goes when it does not follow an edge.
    pub jump: &'a [f64],
    /// Where it goes from a node without outgoing weight.
    pub dangling: &'a [f64],
}

fn check_values(g: Neighbors<'_>, values: &[f64]) -> Result<()> {
    if values.len() == g.node_count() {
        return Ok(());
    }
    Err(Error::InvalidArgument(format!(
        "{} values for {} nodes",
        values.len(),
        g.node_count()
    )))
}

/// Adds to `to` what every node gets from those that lead to it: their value times the weight.
fn spread(
    g: Neighbors<'_>,
    weight: impl Fn(usize) -> f64,
    from: &[f64],
    to: &mut [f64],
    ticker: &Ticker,
) {
    for (u, &value) in from.iter().enumerate() {
        let entries = g.entries(u);
        read(ticker, entries.len());
        for (&v, k) in g.of(u).iter().zip(entries) {
            to[v as usize] += value * weight(k);
        }
    }
}

fn change(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum()
}

fn length(values: &[f64]) -> f64 {
    values.iter().map(|x| x * x).sum::<f64>().sqrt()
}

/// The chance to be at each node of somebody who follows edges in proportion to their weights, or jumps.
/// `None` if it does not settle in time. `O(n + m)` a round.
pub fn pagerank(
    g: Neighbors<'_>,
    weight: impl Fn(usize) -> f64,
    surfer: Surfer<'_>,
    rounds: Rounds,
) -> Result<Option<Vec<f64>>> {
    for values in [surfer.start, surfer.jump, surfer.dangling] {
        check_values(g, values)?;
    }
    let ticker = Ticker::new();
    let n = g.node_count();
    let total = |u: usize| g.entries(u).map(&weight).sum::<f64>();
    // For every node the part that each unit of weight gets, 0 without outgoing weight.
    let shares: Vec<f64> = (0..n)
        .map(|u| {
            ticker.tick();
            let total = total(u);
            if total == 0.0 { 0.0 } else { 1.0 / total }
        })
        .collect();
    let mut x = surfer.start.to_vec();
    for _ in 0..rounds.most {
        let stuck = x.iter().zip(&shares).filter(|(_, share)| **share == 0.0);
        let stuck: f64 = stuck.map(|(x, _)| x).sum();
        let parts: Vec<f64> = x.iter().zip(&shares).map(|(x, share)| x * share).collect();
        let mut next = vec![0.0; n];
        spread(g, &weight, &parts, &mut next, &ticker);
        for (v, x) in next.iter_mut().enumerate() {
            *x = surfer.alpha * (*x + stuck * surfer.dangling[v])
                + (1.0 - surfer.alpha) * surfer.jump[v];
        }
        let changed = change(&next, &x);
        x = next;
        if changed < rounds.change {
            return Ok(Some(x));
        }
    }
    Ok(None)
}

/// The eigenvector centrality: the values of length 1 that stay in proportion when every node adds up those that
/// lead to it. `None` if they do not settle in time. `O(n + m)` a round.
pub fn eigenvector_centrality(
    g: Neighbors<'_>,
    weight: impl Fn(usize) -> f64,
    start: &[f64],
    rounds: Rounds,
) -> Result<Option<Vec<f64>>> {
    check_values(g, start)?;
    let ticker = Ticker::new();
    let mut x = start.to_vec();
    for _ in 0..rounds.most {
        // (A node keeps its own value, too, so that a graph with two sides settles.)
        let mut next = x.clone();
        spread(g, &weight, &x, &mut next, &ticker);
        let length = length(&next);
        let length = if length == 0.0 { 1.0 } else { length };
        next.iter_mut().for_each(|x| *x /= length);
        let changed = change(&next, &x);
        x = next;
        if changed < rounds.change {
            return Ok(Some(x));
        }
    }
    Ok(None)
}

/// The centrality of Katz: every node has `base` and `alpha` times the values that lead to it. `None` if they do
/// not settle in time. `O(n + m)` a round.
pub fn katz_centrality(
    g: Neighbors<'_>,
    weight: impl Fn(usize) -> f64,
    alpha: f64,
    base: &[f64],
    start: &[f64],
    rounds: Rounds,
) -> Result<Option<Vec<f64>>> {
    check_values(g, base)?;
    check_values(g, start)?;
    let ticker = Ticker::new();
    let mut x = start.to_vec();
    for _ in 0..rounds.most {
        let mut next = vec![0.0; x.len()];
        spread(g, &weight, &x, &mut next, &ticker);
        for (x, base) in next.iter_mut().zip(base) {
            *x = alpha * *x + base;
        }
        let changed = change(&next, &x);
        x = next;
        if changed < rounds.change {
            return Ok(Some(x));
        }
    }
    Ok(None)
}

/// Hubs and authorities: a node is a hub in proportion to the authorities that it leads to, and an authority
/// in proportion to the hubs that lead to it. Neither is scaled at the end, but that the greatest hub has
/// 1. `None` if the hubs do not settle in time. `O(n + m)` a round.
pub fn hubs_and_authorities(
    g: Neighbors<'_>,
    weight: impl Fn(usize) -> f64,
    start: &[f64],
    rounds: Rounds,
) -> Result<Option<(Vec<f64>, Vec<f64>)>> {
    check_values(g, start)?;
    let ticker = Ticker::new();
    let mut hubs = start.to_vec();
    for _ in 0..rounds.most {
        let mut authorities = vec![0.0; hubs.len()];
        spread(g, &weight, &hubs, &mut authorities, &ticker);
        let hub = |u: usize| {
            let entries = g.of(u).iter().zip(g.entries(u));
            read(&ticker, entries.len());
            entries
                .map(|(&v, k)| weight(k) * authorities[v as usize])
                .sum::<f64>()
        };
        let mut next: Vec<f64> = (0..hubs.len()).map(hub).collect();
        let most = next.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        next.iter_mut().for_each(|x| *x /= most);
        let changed = change(&next, &hubs);
        hubs = next;
        if changed < rounds.change {
            return Ok(Some((hubs, authorities)));
        }
    }
    Ok(None)
}
