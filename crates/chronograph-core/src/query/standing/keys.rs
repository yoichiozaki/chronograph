//! The positions of matches and rows, whose order is the order in which a query gives them.
//!
//! A query goes through its clauses depth first: the nodes of a pattern's start in ID order, the
//! neighbors of a relationship in ID order (on a directed graph, `Both` takes the outgoing arc
//! before the incoming one), the relationships of a variable-length one from the shorter trail
//! to its extensions, the elements of an `UNWIND` in list order, the clauses one inside the other.
//! The *key* of a match lists what was chosen, step by step: comparing keys, nodes by their IDs,
//! gives the order of the matches on every version, as a handle means the same node on all of
//! them. A stage after the first one goes on from the rows of the stage before, so a key starts
//! with the position of that row.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use super::super::links::Links;
use super::super::value::{V, cmp_with};
use crate::symbols::NamesView;

/// Projected values of a row.
pub(crate) type Values = Arc<[V]>;

/// The position of a match among those of its stage.
#[derive(Clone, Debug)]
pub(crate) struct MatchKey {
    /// The row that the match goes on from (`None` in the first stage).
    pub(crate) input: Option<Arc<OutKey>>,
    /// The choices of the match (see [`Part`]).
    pub(crate) choices: Arc<[u32]>,
    /// The relationships of its variable-length ones, one trail after the other. The matches share
    /// what their trails have in common.
    pub(crate) trails: Links,
}

/// The position of a row in the result of a stage: its sort values, then the key of its first
/// match.
#[derive(Clone, Debug)]
pub(crate) struct OutKey {
    pub(crate) sort: Values,
    pub(crate) at: MatchKey,
}

/// Two matches of one version are the same one if they have the same choices, from the first stage
/// on. (On another version, that match may go on from a row that is somewhere else.)
impl PartialEq for MatchKey {
    fn eq(&self, other: &Self) -> bool {
        self.choices == other.choices
            && self.trails == other.trails
            && match (&self.input, &other.input) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.at == b.at,
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for MatchKey {}

impl Hash for MatchKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.choices.hash(state);
        self.trails.hash(state);
        if let Some(input) = &self.input {
            input.at.hash(state);
        }
    }
}

/// A part of the choices in the keys of a stage.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Part {
    /// A node.
    Node,
    /// The direction of an arc, or the place of an element in a list.
    Number,
    /// The number of relationships of a variable-length one, which are in [`MatchKey::trails`]. A
    /// trail comes before those that go on from its end.
    Trail,
    /// Whether an `OPTIONAL MATCH` matched; if not, the next parts, as many as given, are missing.
    Matched(usize),
}

/// The order of the matches and rows of a stage.
pub(crate) struct Order {
    names: NamesView,
    parts: Vec<Part>,
    /// For every key of the `ORDER BY`, whether it is descending.
    descending: Vec<bool>,
    /// The orders of the rows that the stage goes on from: none in the first stage, one per part
    /// of a `UNION` for the stage that removes its duplicates (whose matches choose the part).
    inputs: Vec<Arc<Order>>,
}

impl Order {
    pub(crate) fn new(
        names: NamesView,
        parts: Vec<Part>,
        descending: Vec<bool>,
        inputs: Vec<Arc<Order>>,
    ) -> Self {
        Order {
            names,
            parts,
            descending,
            inputs,
        }
    }

    fn nodes(&self, a: u32, b: u32) -> Ordering {
        if a == b {
            Ordering::Equal
        } else {
            self.names.get(a).cmp(self.names.get(b))
        }
    }

    /// The order of matches.
    pub(crate) fn matches(&self, a: &MatchKey, b: &MatchKey) -> Ordering {
        let input = match &self.inputs[..] {
            [] => Ordering::Equal,
            [order] => order.inputs_of(a, b),
            orders => {
                let (x, y) = (a.choices[0], b.choices[0]);
                x.cmp(&y).then_with(|| orders[x as usize].inputs_of(a, b))
            }
        };
        input.then_with(|| self.choices(a, b))
    }

    /// The order of the rows, which this order is for, that two matches go on from.
    fn inputs_of(&self, a: &MatchKey, b: &MatchKey) -> Ordering {
        match (&a.input, &b.input) {
            (Some(x), Some(y)) if Arc::ptr_eq(x, y) => Ordering::Equal,
            (Some(x), Some(y)) => self.rows(x, y),
            // (The one row of an aggregation without any match has no first one.)
            (x, y) => x.is_some().cmp(&y.is_some()),
        }
    }

    fn choices(&self, a: &MatchKey, b: &MatchKey) -> Ordering {
        let (xs, ys) = (&a.choices, &b.choices);
        let (mut i, mut p) = (0, 0);
        // The relationships of the trails so far, which are the same ones.
        let mut hops = 0;
        while let Some(part) = self.parts.get(p) {
            p += 1;
            let (Some(&x), Some(&y)) = (xs.get(i), ys.get(i)) else {
                break;
            };
            i += 1;
            let order = match part {
                Part::Node => self.nodes(x, y),
                Part::Number => x.cmp(&y),
                Part::Matched(rest) => {
                    if x == 0 && y == 0 {
                        p += rest;
                    }
                    x.cmp(&y)
                }
                Part::Trail => {
                    hops += x.min(y);
                    let (a, b) = (a.trails.first(hops), b.trails.first(hops));
                    let order = a.cmp_by(b, |a, b| {
                        let nodes = self.nodes(a.node, b.node);
                        nodes.then_with(|| a.against().cmp(&b.against()))
                    });
                    order.then_with(|| x.cmp(&y))
                }
            };
            if order.is_ne() {
                return order;
            }
        }
        xs.len().cmp(&ys.len())
    }

    /// The order of rows.
    pub(crate) fn rows(&self, a: &OutKey, b: &OutKey) -> Ordering {
        let nodes = |x: u32, y: u32| self.nodes(x, y);
        for (i, (x, y)) in a.sort.iter().zip(b.sort.iter()).enumerate() {
            let o = cmp_with(x, y, &nodes);
            let o = if self.descending[i] { o.reverse() } else { o };
            if o != Ordering::Equal {
                return o;
            }
        }
        self.matches(&a.at, &b.at)
    }
}
