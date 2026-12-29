//! Time-respecting (temporal) paths over contact times stored in edge attributes, and time
//! windows.
//!
//! An edge's contacts come from its `time` attribute: a number (one contact) or a list of
//! numbers (several). An optional `duration` attribute gives each contact's traversal time: a
//! number for all of them or a list of the same length; without it contacts are instantaneous.
//! A contact `(u, v, t, λ)` leaves `u` at `t` and reaches `v` at `t + λ`; the contacts of an
//! undirected edge work in both directions, and edges without the `time` attribute have none.
//!
//! A temporal path is a sequence of contacts in which each one departs no earlier than the
//! previous one arrives (`t' >= t + λ`, so instantaneous contacts may chain at one instant).
//! A window `[start, end]` admits contacts departing at or after `start` and arriving at or
//! before `end`. The algorithms are the one-pass methods of Wu et al., "Path Problems in
//! Temporal Graphs" (PVLDB 7(9), 2014): contacts are scanned once in time order (ties by node
//! ID); within a group of contacts departing at the same instant, a contact is relaxed again
//! only when an instantaneous contact improves the node it leaves (enters, for latest
//! departures), in the order repeated passes over the group would take. Times are exact `i64`
//! values when every time, duration and bound is an integer and `f64` otherwise; results are
//! [`Value::Int`] or [`Value::Float`] accordingly. [`time_window`] computes no times: it compares
//! the stored ones with its bounds by their exact values, whatever their types.
//! Times must be finite and durations nonnegative ([`Error::InvalidArgument`] otherwise); an
//! arrival, elapsed time or total duration outside the `i64` or finite `f64` range is an
//! [`Error::Overflow`] in both modes.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BinaryHeap};
use std::sync::Arc;

use super::frozen::Frozen;
use super::{NodeMap, for_each_attributed_edge, to_map};
use crate::attrs::{Attrs, Value};
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};
use crate::multi::{decode_record, record};

/// A time in exact (`i64`) or floating (`f64`) mode.
trait Instant: Copy + PartialOrd + std::fmt::Debug {
    /// Before every time (the bound of an open start).
    const EARLIEST: Self;
    /// After every time (the bound of an open end).
    const LATEST: Self;
    const ZERO: Self;
    fn plus(self, d: Self) -> Result<Self>;
    fn minus(self, d: Self) -> Result<Self>;
    fn value(self) -> Value;
    fn of(value: &Value) -> Self;
}

impl Instant for i64 {
    const EARLIEST: i64 = i64::MIN;
    const LATEST: i64 = i64::MAX;
    const ZERO: i64 = 0;
    fn plus(self, d: i64) -> Result<i64> {
        self.checked_add(d).ok_or(Error::Overflow("time"))
    }
    fn minus(self, d: i64) -> Result<i64> {
        self.checked_sub(d).ok_or(Error::Overflow("time"))
    }
    fn value(self) -> Value {
        Value::Int(self)
    }
    fn of(value: &Value) -> i64 {
        match value {
            Value::Int(i) => *i,
            _ => unreachable!("exact mode holds integers only"),
        }
    }
}

impl Instant for f64 {
    const EARLIEST: f64 = f64::NEG_INFINITY;
    const LATEST: f64 = f64::INFINITY;
    const ZERO: f64 = 0.0;
    // Inputs are finite, so an infinite result is an overflow, as for integers.
    fn plus(self, d: f64) -> Result<f64> {
        finite_time(self + d)
    }
    fn minus(self, d: f64) -> Result<f64> {
        finite_time(self - d)
    }
    fn value(self) -> Value {
        Value::Float(self)
    }
    fn of(value: &Value) -> f64 {
        match value {
            Value::Int(i) => *i as f64,
            Value::Float(x) => *x,
            _ => unreachable!("times are numbers"),
        }
    }
}

/// A derived float time, or `Overflow` if it left the `f64` range.
fn finite_time(x: f64) -> Result<f64> {
    if x.is_finite() {
        Ok(x)
    } else {
        Err(Error::Overflow("time"))
    }
}

/// One directed use of a contact: leaves `u` at `t`, reaches `v` at `arrive`.
#[derive(Clone, Copy, Debug)]
struct Contact<T> {
    t: T,
    arrive: T,
    len: T,
    u: usize,
    v: usize,
}

/// A contact as read from the attributes, before the time mode is fixed.
struct RawContact {
    u: usize,
    v: usize,
    t: Value,
    len: Value,
}

/// Whether `value` is a finite int or float (and, for `nonnegative`, at least zero); `Some(true)`
/// for a float.
fn number_kind(value: &Value, nonnegative: bool) -> Option<bool> {
    match value {
        Value::Int(i) => (!nonnegative || *i >= 0).then_some(false),
        Value::Float(x) => (x.is_finite() && (!nonnegative || *x >= 0.0)).then_some(true),
        _ => None,
    }
}

/// Every contact of the snapshot, plus whether any time or duration is a float.
fn raw_contacts(
    snapshot: &Snapshot,
    g: &Frozen,
    time: &str,
    duration: &str,
) -> Result<(Vec<RawContact>, bool)> {
    let mut out = Vec::new();
    let mut float = false;
    for_each_attributed_edge(snapshot, g, |u, v, attrs| {
        let Some(times) = attrs.get(time) else {
            return Ok(());
        };
        let edge = || format!("edge ({:?}, {:?})", &*g.ids[u], &*g.ids[v]);
        let times: Vec<&Value> = match times {
            Value::List(items) => items.iter().collect(),
            one => vec![one],
        };
        let duration_kind = |len: &Value| {
            number_kind(len, true).ok_or_else(|| {
                Error::InvalidArgument(format!(
                    "{}: durations in {duration:?} must be finite nonnegative numbers, got {len}",
                    edge()
                ))
            })
        };
        let lens: Vec<Option<&Value>> = match attrs.get(duration) {
            None => vec![None; times.len()],
            Some(Value::List(items)) if items.len() == times.len() => {
                items.iter().map(Some).collect()
            }
            Some(Value::List(_)) => {
                return Err(Error::InvalidArgument(format!(
                    "{}: attribute {duration:?} lists a different number of durations than \
                     {time:?} lists times",
                    edge()
                )));
            }
            Some(one) => {
                if times.is_empty() {
                    duration_kind(one)?;
                }
                vec![Some(one); times.len()]
            }
        };
        let zero = Value::Int(0);
        for (t, len) in times.into_iter().zip(lens) {
            g.tick();
            let t_float = number_kind(t, false).ok_or_else(|| {
                Error::InvalidArgument(format!(
                    "{}: contact times in {time:?} must be finite numbers, got {t}",
                    edge()
                ))
            })?;
            let len = len.unwrap_or(&zero);
            let len_float = duration_kind(len)?;
            float |= t_float || len_float;
            out.push(RawContact {
                u,
                v,
                t: t.clone(),
                len: len.clone(),
            });
            if !g.directed && u != v {
                out.push(RawContact {
                    u: v,
                    v: u,
                    t: t.clone(),
                    len: len.clone(),
                });
            }
        }
        Ok(())
    })?;
    Ok((out, float))
}

/// Contacts in time order (ties by tail, head and arrival).
fn contacts<T: Instant>(raw: &[RawContact]) -> Result<Vec<Contact<T>>> {
    let ticker = Ticker::new();
    let mut out = Vec::with_capacity(raw.len());
    for r in raw {
        ticker.tick();
        let (t, len) = (T::of(&r.t), T::of(&r.len));
        out.push(Contact {
            t,
            arrive: t.plus(len)?,
            len,
            u: r.u,
            v: r.v,
        });
    }
    cancel::stable_sort_by(&mut out, |a: &Contact<T>, b| {
        a.t.partial_cmp(&b.t)
            .expect("times are finite")
            .then((a.u, a.v).cmp(&(b.u, b.v)))
            .then(a.arrive.partial_cmp(&b.arrive).expect("times are finite"))
    });
    Ok(out)
}

/// Validates an optional bound; `Some(true)` if it is a float.
fn bound_kind(bound: Option<&Value>, what: &str) -> Result<bool> {
    match bound {
        None => Ok(false),
        Some(v) => number_kind(v, false).ok_or_else(|| {
            Error::InvalidArgument(format!("{what} must be a finite number, got {v}"))
        }),
    }
}

fn bound<T: Instant>(value: Option<&Value>, open: T) -> T {
    value.map_or(open, T::of)
}

/// Runs `$body` with `$T` bound to the time type of the snapshot's contacts and bounds, and
/// `$c` to the contacts in time order.
macro_rules! with_contacts {
    ($snapshot:expr, $g:expr, $time:expr, $duration:expr, [$($b:expr),*], |$T:ident, $c:ident| $body:block) => {{
        let (raw, mut float) = raw_contacts($snapshot, $g, $time, $duration)?;
        $(float |= bound_kind($b.0, $b.1)?;)*
        if float {
            type $T = f64;
            let $c = contacts::<$T>(&raw)?;
            $body
        } else {
            type $T = i64;
            let $c = contacts::<$T>(&raw)?;
            $body
        }
    }};
}

/// Runs of contacts departing at the same instant, with the offset of each run.
fn groups<T: Instant>(contacts: &[Contact<T>]) -> impl Iterator<Item = (usize, &[Contact<T>])> {
    let mut offset = 0;
    contacts.chunk_by(|a, b| a.t == b.t).map(move |g| {
        let start = offset;
        offset += g.len();
        (start, g)
    })
}

/// Relaxes the contacts of a group departing at one instant, as repeated passes over the group
/// in order until a pass improves nothing would, without rescanning the whole group.
///
/// `relax(k)` relaxes contact `k` and returns the node whose improvement can enable further
/// contacts at this instant (only instantaneous contacts can), if any; `key(c)` is the node
/// whose improvement enables contact `c` (its tail, or its head for latest departures). A
/// contact whose key node did not change since it was last relaxed cannot improve anything,
/// so only the contacts of improved nodes are relaxed again, in the (pass, position) order of
/// the passes. Returns the number of positions examined for rescheduling.
fn settle<T: Instant>(
    group: &[Contact<T>],
    key: impl Fn(&Contact<T>) -> usize,
    mut relax: impl FnMut(usize) -> Result<Option<usize>>,
) -> Result<usize> {
    let mut checks = 0;
    let ticker = Ticker::new();
    ticker.tick_by(1 + group.len() / 8);
    if !group.iter().any(|c| c.arrive == c.t) {
        for k in 0..group.len() {
            relax(k)?;
        }
        return Ok(0);
    }
    let mut waiting: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut heap: BinaryHeap<Reverse<(usize, usize)>> = BinaryHeap::new();
    // Only positions already visited and not queued need scheduling. Further improvements
    // before their next visit are picked up by that same visit.
    let mut visit = |pass: usize, at: usize, heap: &mut BinaryHeap<_>| -> Result<()> {
        waiting.entry(key(&group[at])).or_default().push(at);
        if let Some(node) = relax(at)?
            && let Some(positions) = waiting.get_mut(&node)
        {
            for q in positions.drain(..) {
                ticker.tick();
                checks += 1;
                let p = if q > at { pass } else { pass + 1 };
                heap.push(Reverse((p, q)));
            }
        }
        Ok(())
    };
    for k in 0..group.len() {
        visit(1, k, &mut heap)?;
    }
    while let Some(Reverse((pass, k))) = heap.pop() {
        ticker.tick();
        visit(pass, k, &mut heap)?;
    }
    Ok(checks)
}

/// Earliest arrival times from `x` and the last contact of one earliest-arrival path per node.
fn earliest<'a, T: Instant + 'a>(
    n: usize,
    runs: impl IntoIterator<Item = (usize, &'a [Contact<T>])>,
    x: usize,
    start: T,
    end: T,
) -> Result<(Vec<Option<T>>, Vec<usize>)> {
    let mut arrival: Vec<Option<T>> = vec![None; n];
    let mut last = vec![usize::MAX; n];
    arrival[x] = Some(start);
    for (offset, group) in runs {
        let t = group[0].t;
        if t < start {
            continue;
        }
        if t > end {
            break;
        }
        settle(
            group,
            |c| c.u,
            |k| {
                let c = &group[k];
                if c.arrive <= end
                    && arrival[c.u].is_some_and(|a| a <= t)
                    && arrival[c.v].is_none_or(|a| c.arrive < a)
                {
                    arrival[c.v] = Some(c.arrive);
                    last[c.v] = offset + k;
                    return Ok((c.arrive <= t).then_some(c.v));
                }
                Ok(None)
            },
        )?;
    }
    Ok((arrival, last))
}

/// Latest departure times towards `y`.
fn latest<T: Instant>(
    n: usize,
    contacts: &[Contact<T>],
    y: usize,
    start: T,
    end: T,
) -> Result<Vec<Option<T>>> {
    let mut departure: Vec<Option<T>> = vec![None; n];
    departure[y] = Some(end);
    let mut runs: Vec<(usize, &[Contact<T>])> = groups(contacts).collect();
    runs.reverse();
    for (_, group) in runs {
        let t = group[0].t;
        if t < start {
            break;
        }
        settle(
            group,
            |c| c.v,
            |k| {
                let c = &group[k];
                if c.arrive <= end
                    && departure[c.v].is_some_and(|d| c.arrive <= d)
                    && departure[c.u].is_none_or(|d| t > d)
                {
                    departure[c.u] = Some(t);
                    return Ok(Some(c.u));
                }
                Ok(None)
            },
        )?;
    }
    Ok(departure)
}

/// Shortest durations (arrival minus departure) of journeys from `x`. Each node keeps the
/// journeys that are not dominated (a later start or an earlier arrival) as `(start, arrival)`
/// pairs, both strictly increasing.
fn fastest<T: Instant>(
    n: usize,
    contacts: &[Contact<T>],
    x: usize,
    start: T,
    end: T,
) -> Result<Vec<Option<T>>> {
    let mut journeys: Vec<Vec<(T, T)>> = vec![Vec::new(); n];
    let mut best: Vec<Option<T>> = vec![None; n];
    best[x] = Some(T::ZERO);
    for (_, group) in groups(contacts) {
        let t = group[0].t;
        if t < start {
            continue;
        }
        if t > end {
            break;
        }
        settle(
            group,
            |c| c.u,
            |k| {
                let c = &group[k];
                if c.arrive > end || c.v == x {
                    return Ok(None);
                }
                let begin = if c.u == x {
                    Some(t)
                } else {
                    let list = &journeys[c.u];
                    let usable = list.partition_point(|p| p.1 <= t);
                    usable.checked_sub(1).map(|i| list[i].0)
                };
                let Some(begin) = begin else {
                    return Ok(None);
                };
                if insert_journey(&mut journeys[c.v], (begin, c.arrive)) {
                    let d = c.arrive.minus(begin)?;
                    if best[c.v].is_none_or(|b| d < b) {
                        best[c.v] = Some(d);
                    }
                    return Ok((c.arrive <= t).then_some(c.v));
                }
                Ok(None)
            },
        )?;
    }
    Ok(best)
}

/// Inserts a `(start, arrival)` journey unless an existing one starts no earlier and arrives no
/// later; removes the journeys it dominates. Whether it was inserted.
fn insert_journey<T: Instant>(list: &mut Vec<(T, T)>, (s, a): (T, T)) -> bool {
    let i = list.partition_point(|p| p.0 < s);
    if list.get(i).is_some_and(|p| p.1 <= a) {
        return false;
    }
    let k = list[..i].partition_point(|p| p.1 < a);
    let end = if list.get(i).is_some_and(|p| p.0 == s) {
        i + 1
    } else {
        i
    };
    list.splice(k..end, [(s, a)]);
    true
}

/// Smallest total `step` (durations, or contact counts) of journeys from `x`. Each node keeps
/// `(arrival, distance)` pairs with arrivals increasing and distances decreasing.
fn shortest<T: Instant, D: Instant>(
    n: usize,
    contacts: &[Contact<T>],
    x: usize,
    start: T,
    end: T,
    step: impl Fn(&Contact<T>) -> D,
) -> Result<Vec<Option<D>>> {
    let mut labels: Vec<Vec<(T, D)>> = vec![Vec::new(); n];
    labels[x].push((start, D::ZERO));
    let mut best: Vec<Option<D>> = vec![None; n];
    best[x] = Some(D::ZERO);
    for (_, group) in groups(contacts) {
        let t = group[0].t;
        if t < start {
            continue;
        }
        if t > end {
            break;
        }
        settle(
            group,
            |c| c.u,
            |k| {
                let c = &group[k];
                if c.arrive > end {
                    return Ok(None);
                }
                let list = &labels[c.u];
                let usable = list.partition_point(|p| p.0 <= t);
                let Some(i) = usable.checked_sub(1) else {
                    return Ok(None);
                };
                let d = list[i].1.plus(step(c))?;
                if insert_label(&mut labels[c.v], (c.arrive, d)) {
                    if best[c.v].is_none_or(|b| d < b) {
                        best[c.v] = Some(d);
                    }
                    return Ok((c.arrive <= t).then_some(c.v));
                }
                Ok(None)
            },
        )?;
    }
    Ok(best)
}

/// Inserts an `(arrival, distance)` label unless one arrives no later with no larger distance;
/// removes the labels it dominates. Whether it was inserted.
fn insert_label<T: Instant, D: Instant>(list: &mut Vec<(T, D)>, (a, d): (T, D)) -> bool {
    let i = list.partition_point(|p| p.0 <= a);
    if i > 0 && list[i - 1].1 <= d {
        return false;
    }
    let k = list[..i].partition_point(|p| p.0 < a);
    let end = i + list[i..].partition_point(|p| p.1 >= d);
    list.splice(k..end, [(a, d)]);
    true
}

fn values<T: Instant>(g: &Frozen, times: &[Option<T>]) -> NodeMap<Value> {
    to_map(
        g,
        times
            .iter()
            .enumerate()
            .filter_map(|(v, t)| t.map(|t| (v, t.value()))),
    )
}

/// One contact of a path: `(u, v, departure time)`.
pub type TemporalStep = (Arc<str>, Arc<str>, Value);

/// One contact of a path in detail ([`earliest_arrival_legs`]).
#[derive(Clone, Debug, PartialEq)]
pub struct TemporalLeg {
    /// The node it leaves.
    pub u: Arc<str>,
    /// The node it reaches.
    pub v: Arc<str>,
    /// The key of the parallel edge, `None` if the graph is not a multigraph.
    pub key: Option<Arc<str>>,
    /// Which of the times of the edge it is, from 0 (0 also for a time that is not in a list).
    pub position: usize,
    /// When it leaves `u`.
    pub departure: Value,
    /// When it reaches `v`.
    pub arrival: Value,
}

/// The earliest time each node can be reached from `source`, leaving no earlier than `start`
/// and arriving no later than `end` (`None`: no limit), using the contacts in the edge attributes
/// `time` and `duration` (see the module documentation). The source maps to `start`; nodes that
/// cannot be reached are absent. `O(m log m)` for `m` contacts.
pub fn earliest_arrival_times(
    snapshot: &Snapshot,
    source: &str,
    start: &Value,
    end: Option<&Value>,
    time: &str,
    duration: &str,
) -> Result<NodeMap<Value>> {
    let g = snapshot.frozen();
    let x = g.index(source)?;
    with_contacts!(
        snapshot,
        &g,
        time,
        duration,
        [(Some(start), "start"), (end, "end")],
        |T, c| {
            let (arrival, _) =
                earliest::<T>(g.n(), groups(&c), x, T::of(start), bound(end, T::LATEST))?;
            Ok(values(&g, &arrival))
        }
    )
}

/// One earliest-arrival path from `source` to `target` within the window, as its contacts
/// `(u, v, departure)`, or `None` if `target` cannot be reached (`[]` for the source itself).
pub fn earliest_arrival_path(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    start: &Value,
    end: Option<&Value>,
    time: &str,
    duration: &str,
) -> Result<Option<Vec<TemporalStep>>> {
    let g = snapshot.frozen();
    let (x, y) = (g.index(source)?, g.index(target)?);
    with_contacts!(
        snapshot,
        &g,
        time,
        duration,
        [(Some(start), "start"), (end, "end")],
        |T, c| {
            let (arrival, last) =
                earliest::<T>(g.n(), groups(&c), x, T::of(start), bound(end, T::LATEST))?;
            if arrival[y].is_none() {
                return Ok(None);
            }
            let steps = back(&g, &c, &last, x, y)
                .into_iter()
                .map(|c| (g.id(c.u), g.id(c.v), c.t.value()))
                .collect();
            Ok(Some(steps))
        }
    )
}

/// The path of [`earliest_arrival_path`] with what tells its contacts apart: which parallel edge
/// each one belongs to, which of the times of that edge it is, and when it arrives. Of contacts
/// that agree in ends, departure and arrival, it is the first one by key and position.
pub fn earliest_arrival_legs(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    start: &Value,
    end: Option<&Value>,
    time: &str,
    duration: &str,
) -> Result<Option<Vec<TemporalLeg>>> {
    let g = snapshot.frozen();
    let (x, y) = (g.index(source)?, g.index(target)?);
    with_contacts!(
        snapshot,
        &g,
        time,
        duration,
        [(Some(start), "start"), (end, "end")],
        |T, c| {
            let (arrival, last) =
                earliest::<T>(g.n(), groups(&c), x, T::of(start), bound(end, T::LATEST))?;
            if arrival[y].is_none() {
                return Ok(None);
            }
            let mut legs = Vec::new();
            for contact in back(&g, &c, &last, x, y) {
                let (u, v) = (g.id(contact.u), g.id(contact.v));
                let (key, position) = origin(snapshot, &g, &u, &v, &contact, time, duration)?;
                legs.push(TemporalLeg {
                    u,
                    v,
                    key,
                    position,
                    departure: contact.t.value(),
                    arrival: contact.arrive.value(),
                });
            }
            Ok(Some(legs))
        }
    )
}

/// The contacts of the path from `x` to `y` that ends with the contact `last[y]`.
fn back<T: Instant>(
    g: &Frozen,
    contacts: &[Contact<T>],
    last: &[usize],
    x: usize,
    y: usize,
) -> Vec<Contact<T>> {
    let mut path = Vec::new();
    let mut v = y;
    while v != x {
        g.tick();
        let contact = contacts[last[v]];
        path.push(contact);
        v = contact.u;
    }
    path.reverse();
    path
}

/// The key of the parallel edge (`None` unless in a multigraph) and the position among its times
/// where `contact`, one from `u` to `v`, comes from: the first one that departs and arrives then.
/// Only the edges of a path are asked for this, so the contacts need not carry it.
fn origin<T: Instant>(
    snapshot: &Snapshot,
    g: &Frozen,
    u: &str,
    v: &str,
    contact: &Contact<T>,
    time: &str,
    duration: &str,
) -> Result<(Option<Arc<str>>, usize)> {
    let edges: Vec<(Option<Arc<str>>, Arc<Attrs>)> = if snapshot.is_multigraph() {
        snapshot
            .parallel_edges_between(u, v)?
            .into_iter()
            .map(|e| (Some(e.key), e.attrs))
            .collect()
    } else {
        vec![(None, snapshot.edge_attrs(u, v)?)]
    };
    for (key, attrs) in edges {
        let times = match attrs.get(time) {
            None => continue,
            Some(Value::List(items)) => &items[..],
            Some(one) => std::slice::from_ref(one),
        };
        for (i, t) in times.iter().enumerate() {
            g.tick();
            let len = match attrs.get(duration) {
                None => T::ZERO,
                Some(Value::List(items)) => T::of(&items[i]),
                Some(one) => T::of(one),
            };
            let t = T::of(t);
            if t == contact.t && t.plus(len)? == contact.arrive {
                return Ok((key, i));
            }
        }
    }
    unreachable!("a contact comes from an edge")
}

/// The latest time each node can be left and still reach `target` by `end`, departing no earlier
/// than `start` (`None`: no limit). The target maps to `end`; nodes that cannot reach it are
/// absent. `O(m log m)`.
pub fn latest_departure_times(
    snapshot: &Snapshot,
    target: &str,
    end: &Value,
    start: Option<&Value>,
    time: &str,
    duration: &str,
) -> Result<NodeMap<Value>> {
    let g = snapshot.frozen();
    let y = g.index(target)?;
    with_contacts!(
        snapshot,
        &g,
        time,
        duration,
        [(Some(end), "end"), (start, "start")],
        |T, c| {
            let departure = latest::<T>(g.n(), &c, y, bound(start, T::EARLIEST), T::of(end))?;
            Ok(values(&g, &departure))
        }
    )
}

/// The shortest duration (arrival minus departure from `source`) of a temporal path from `source`
/// to each node within the window; `0` for the source, absent if unreachable. Wu et al.'s
/// one-pass algorithm over non-dominated `(start, arrival)` pairs.
pub fn fastest_temporal_durations(
    snapshot: &Snapshot,
    source: &str,
    start: Option<&Value>,
    end: Option<&Value>,
    time: &str,
    duration: &str,
) -> Result<NodeMap<Value>> {
    let g = snapshot.frozen();
    let x = g.index(source)?;
    with_contacts!(
        snapshot,
        &g,
        time,
        duration,
        [(start, "start"), (end, "end")],
        |T, c| {
            let best = fastest::<T>(
                g.n(),
                &c,
                x,
                bound(start, T::EARLIEST),
                bound(end, T::LATEST),
            )?;
            Ok(values(&g, &best))
        }
    )
}

/// The smallest total duration (or, with `hops`, the fewest contacts, as an integer) of a
/// temporal path from `source` to each node within the window; `0` for the source, absent if
/// unreachable. Wu et al.'s one-pass algorithm over non-dominated `(arrival, distance)` pairs.
pub fn shortest_temporal_distances(
    snapshot: &Snapshot,
    source: &str,
    start: Option<&Value>,
    end: Option<&Value>,
    time: &str,
    duration: &str,
    hops: bool,
) -> Result<NodeMap<Value>> {
    let g = snapshot.frozen();
    let x = g.index(source)?;
    with_contacts!(
        snapshot,
        &g,
        time,
        duration,
        [(start, "start"), (end, "end")],
        |T, c| {
            let (s, e) = (bound(start, T::EARLIEST), bound(end, T::LATEST));
            if hops {
                let best = shortest::<T, i64>(g.n(), &c, x, s, e, |_| 1)?;
                Ok(values(&g, &best))
            } else {
                let best = shortest::<T, T>(g.n(), &c, x, s, e, |c| c.len)?;
                Ok(values(&g, &best))
            }
        }
    )
}

/// Order of two finite numbers by their exact values: an integer and a float are not rounded to
/// a common type, so equal instants are never told apart.
fn compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Int(x), Value::Float(y)) => int_float(*x, *y),
        (Value::Float(x), Value::Int(y)) => int_float(*y, *x).reverse(),
        _ => f64::of(a)
            .partial_cmp(&f64::of(b))
            .expect("finite numbers compare"),
    }
}

/// Exact order of an integer and a finite float.
fn int_float(i: i64, x: f64) -> Ordering {
    const LIMIT: f64 = 9_223_372_036_854_775_808.0; // 2^63
    if x >= LIMIT {
        Ordering::Less
    } else if x < -LIMIT {
        Ordering::Greater
    } else {
        // The integer part of x is an i64.
        let whole = x.trunc();
        i.cmp(&(whole as i64))
            .then_with(|| whole.partial_cmp(&x).expect("x is finite"))
    }
}

/// The graph restricted to the contacts with `start <= time < end`: every node (with its
/// attributes) and every edge with at least one such contact, its other attributes unchanged and
/// list-valued `time` and `duration` attributes reduced to the contacts in the window. Edges
/// without the `time` attribute are dropped. Times and bounds compare by their exact values, an
/// integer with a float too, so contacts at one instant are in the same windows. A new root
/// snapshot that starts its own lineage. `O(n log n + m log m + c)` for `c` contacts, besides
/// copying the kept attributes.
pub fn time_window(
    snapshot: &Snapshot,
    start: &Value,
    end: &Value,
    time: &str,
    duration: &str,
) -> Result<Snapshot> {
    let ticker = Ticker::new();
    bound_kind(Some(start), "start")?;
    bound_kind(Some(end), "end")?;
    // Validates every contact like the path functions do.
    let g = snapshot.frozen();
    raw_contacts(snapshot, &g, time, duration)?;
    let inside =
        |t: &Value| compare(t, start) != Ordering::Less && compare(t, end) == Ordering::Less;
    // The attributes an edge keeps in the window, `None` if it has no contact there.
    let keep = |attrs: &Attrs| -> Option<Attrs> {
        let times = attrs.get(time)?;
        let mut kept: Attrs = attrs.clone();
        match times {
            Value::List(items) => {
                let keep: Vec<bool> = items.iter().map(inside).collect();
                if !keep.contains(&true) {
                    return None;
                }
                let filter = |list: &[Value]| -> Value {
                    Value::from(
                        list.iter()
                            .zip(&keep)
                            .filter(|(_, k)| **k)
                            .map(|(x, _)| x.clone())
                            .collect::<Vec<Value>>(),
                    )
                };
                kept.insert(Arc::from(time), filter(items));
                if let Some(Value::List(lens)) = attrs.get(duration) {
                    kept.insert(Arc::from(duration), filter(lens));
                }
            }
            one => {
                if !inside(one) {
                    return None;
                }
            }
        }
        Some(kept)
    };
    // The kept edges and their attributes (of a multigraph: their records), stored in one batch
    // each. One by one, every edge of a hub would copy the attributes of the ones before it.
    let mut edges = Vec::new();
    let mut attrs = Vec::new();
    for (u, v, weight, all) in snapshot.edges_with_attrs() {
        ticker.tick();
        if snapshot.is_multigraph() {
            let mut least = None::<u64>;
            for (key, value) in all.iter() {
                ticker.tick();
                let Some((weight, all)) = decode_record(value) else {
                    continue;
                };
                if let Some(kept) = keep(&all) {
                    least = Some(least.map_or(weight, |l| l.min(weight)));
                    let value = record(weight, Arc::new(kept));
                    attrs.push((u.clone(), v.clone(), key.clone(), value));
                }
            }
            edges.extend(least.map(|weight| (u, v, weight)));
        } else if let Some(kept) = keep(&all) {
            attrs.extend(
                kept.into_iter()
                    .map(|(key, value)| (u.clone(), v.clone(), key, value)),
            );
            edges.push((u, v, weight));
        }
    }
    let nodes = snapshot.nodes_with_attrs();
    let mut out = if snapshot.is_multigraph() {
        Graph::new_multi(snapshot.is_directed()).draft()
    } else {
        Graph::new(snapshot.is_directed()).draft()
    };
    out.unlocked(|g| {
        g.add_nodes(nodes.iter().map(|(id, _)| id))?;
        g.set_node_attrs(nodes.iter().flat_map(|(id, attrs)| {
            attrs
                .iter()
                .map(move |(key, value)| (id, key, value.clone()))
        }))?;
        g.add_edges(edges)?;
        g.set_edge_attrs(attrs)
    })?;
    Ok(out.commit("time window"))
}

#[cfg(test)]
mod tests {
    use super::super::rng::Rng;
    use super::*;

    fn contact(u: usize, v: usize, t: i64, len: i64) -> Contact<i64> {
        Contact {
            t,
            arrive: t + len,
            len,
            u,
            v,
        }
    }

    /// One group sorted as [`contacts`] sorts it.
    fn sorted(mut group: Vec<Contact<i64>>) -> Vec<Contact<i64>> {
        group.sort_by_key(|c| (c.u, c.v, c.arrive));
        group
    }

    /// Earliest arrivals within one group from the `ready` nodes, relaxed by repeated full
    /// passes (the former method) or by `settle`: arrivals, last contacts and contact visits.
    fn earliest_group(
        group: &[Contact<i64>],
        n: usize,
        ready: &[usize],
        passes: bool,
    ) -> (Vec<Option<i64>>, Vec<usize>, usize) {
        let t = group[0].t;
        let mut arrival: Vec<Option<i64>> = vec![None; n];
        for &r in ready {
            arrival[r] = Some(t);
        }
        let mut last = vec![usize::MAX; n];
        let mut visits = 0;
        let relax = |k: usize, arrival: &mut Vec<Option<i64>>, last: &mut Vec<usize>| {
            let c = &group[k];
            if arrival[c.u].is_some_and(|a| a <= t) && arrival[c.v].is_none_or(|a| c.arrive < a) {
                arrival[c.v] = Some(c.arrive);
                last[c.v] = k;
                (true, (c.arrive <= t).then_some(c.v))
            } else {
                (false, None)
            }
        };
        if passes {
            let instantaneous = group.iter().any(|c| c.arrive == c.t);
            loop {
                let mut changed = false;
                for k in 0..group.len() {
                    visits += 1;
                    changed |= relax(k, &mut arrival, &mut last).0;
                }
                if !(changed && instantaneous) {
                    break;
                }
            }
        } else {
            settle(
                group,
                |c| c.u,
                |k| {
                    visits += 1;
                    Ok(relax(k, &mut arrival, &mut last).1)
                },
            )
            .unwrap();
        }
        (arrival, last, visits)
    }

    /// Latest departures within one group towards the `ready` nodes (departure t), likewise.
    fn latest_group(
        group: &[Contact<i64>],
        n: usize,
        ready: &[usize],
        passes: bool,
    ) -> (Vec<Option<i64>>, usize) {
        let t = group[0].t;
        let mut departure: Vec<Option<i64>> = vec![None; n];
        for &r in ready {
            departure[r] = Some(t);
        }
        let mut visits = 0;
        let relax = |k: usize, departure: &mut Vec<Option<i64>>| {
            let c = &group[k];
            if departure[c.v].is_some_and(|d| c.arrive <= d) && departure[c.u].is_none_or(|d| t > d)
            {
                departure[c.u] = Some(t);
                Some(c.u)
            } else {
                None
            }
        };
        if passes {
            let instantaneous = group.iter().any(|c| c.arrive == c.t);
            loop {
                let mut changed = false;
                for k in 0..group.len() {
                    visits += 1;
                    changed |= relax(k, &mut departure).is_some();
                }
                if !(changed && instantaneous) {
                    break;
                }
            }
        } else {
            settle(
                group,
                |c| c.v,
                |k| {
                    visits += 1;
                    Ok(relax(k, &mut departure))
                },
            )
            .unwrap();
        }
        (departure, visits)
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn earliest_keeps_large_contact_positions() {
        let group = [contact(0, 1, 1, 0)];
        let offset = 1usize << 32;
        let (_, last) = earliest(2, [(offset, group.as_slice())], 0, 1, 1).unwrap();
        assert_eq!(last[1], offset);
    }

    #[test]
    fn repeated_improvements_do_not_scan_pending_exits() {
        let k = 64;
        let mut group: Vec<_> = (0..k).map(|u| contact(u, k, 0, 0)).collect();
        group.extend((1..=k).map(|i| contact(k, k + i, 0, 0)));
        let mut labels = Vec::new();
        let checks = settle(
            &group,
            |c| c.u,
            |i| {
                if i < k {
                    assert!(insert_label(&mut labels, (0_i64, (k - i) as i64)));
                    assert_eq!(labels.len(), 1);
                    Ok(Some(k))
                } else {
                    assert_eq!(labels, [(0, 1)]);
                    Ok(None)
                }
            },
        )
        .unwrap();
        assert_eq!(checks, 0);
    }

    #[test]
    fn integers_and_floats_compare_by_exact_value() {
        let two53 = 1i64 << 53;
        // Ascending; equal values in one group.
        let groups: [&[Value]; 12] = [
            &[Value::Float(f64::MIN)],
            &[Value::Float(-9_223_372_036_854_777_856.0)], // the float below -2^63
            &[
                Value::Int(i64::MIN),
                Value::Float(-9_223_372_036_854_775_808.0),
            ],
            &[Value::Int(-two53 - 1)],
            &[Value::Int(-two53), Value::Float(-(two53 as f64))],
            &[Value::Float(-0.5)],
            &[Value::Int(0), Value::Float(0.0), Value::Float(-0.0)],
            &[Value::Float(1e-300)],
            &[Value::Int(two53), Value::Float(two53 as f64)],
            &[Value::Int(two53 + 1)],
            &[Value::Int(i64::MAX)],
            &[Value::Float(9_223_372_036_854_775_808.0)], // 2^63
        ];
        for (i, x) in groups.iter().enumerate() {
            for (j, y) in groups.iter().enumerate() {
                for (a, b) in x.iter().flat_map(|a| y.iter().map(move |b| (a, b))) {
                    assert_eq!(compare(a, b), i.cmp(&j), "{a} {b}");
                }
            }
        }
    }

    #[test]
    fn windows_write_every_edge_attribute_once() {
        use crate::graph::work::{EDGE_ATTR_ENTRIES_WRITTEN as WRITTEN, take};
        let n = 500;
        let names: Vec<String> = (0..n).map(|i| format!("v{i:03}")).collect();
        let contact = |i: usize| {
            let times = vec![Value::Int(i as i64 % 5), Value::Int(7)];
            let lens = vec![Value::Int(i as i64), Value::Int(1)];
            [
                ("time", Value::from(times)),
                ("duration", Value::from(lens)),
                ("line", Value::Int(i as i64)),
            ]
        };
        // An out-star, whose hub owns the attributes of every edge, and the same with two
        // parallel edges per leaf, of which one has no contact in the window.
        for multi in [false, true] {
            let mut g = if multi {
                Graph::new_multi(true)
            } else {
                Graph::new(true)
            };
            g.add_nodes(names.iter().map(String::as_str).chain(["hub"]))
                .unwrap();
            for (i, v) in names.iter().enumerate() {
                if multi {
                    g.add_parallel_edge("hub", v, Some("k"), 9, contact(i))
                        .unwrap();
                    g.add_parallel_edge("hub", v, Some("late"), 1, [("time", Value::Int(7))])
                        .unwrap();
                } else {
                    g.add_edge_with_attrs("hub", v, 9, contact(i)).unwrap();
                }
            }
            let s = g.commit("star");
            take(&WRITTEN);
            let w = time_window(&s, &Value::Int(1), &Value::Int(5), "time", "duration").unwrap();
            let kept: Vec<usize> = (0..n).filter(|i| i % 5 != 0).collect();
            assert_eq!(take(&WRITTEN), kept.len(), "multigraph: {multi}");
            assert_eq!(w.edge_count(), kept.len());
            for i in kept {
                let v = names[i].as_str();
                assert_eq!(w.weight("hub", v).unwrap(), 9);
                let attrs = if multi {
                    let parallel = w.parallel_edges_between("hub", v).unwrap();
                    assert_eq!(parallel.len(), 1);
                    assert_eq!(&*parallel[0].key, "k");
                    parallel[0].attrs.clone()
                } else {
                    w.edge_attrs("hub", v).unwrap()
                };
                let mut want = Attrs::new();
                want.insert("time".into(), vec![Value::Int(i as i64 % 5)].into());
                want.insert("duration".into(), vec![Value::Int(i as i64)].into());
                want.insert("line".into(), Value::Int(i as i64));
                assert_eq!(*attrs, want);
            }
        }
    }

    #[test]
    fn same_instant_chains_take_linear_work() {
        let n = 200;
        // Descending IDs: every full pass enables one more contact of the chain.
        let down = sorted((1..=n).map(|i| contact(i, i - 1, 0, 0)).collect());
        let (old, old_last, old_visits) = earliest_group(&down, n + 1, &[n], true);
        let (new, new_last, visits) = earliest_group(&down, n + 1, &[n], false);
        assert_eq!((&new, &new_last), (&old, &old_last));
        assert!(new.iter().all(Option::is_some));
        assert_eq!(old_visits, n * (n + 1));
        assert!(visits <= 2 * n, "{visits}");
        // Latest departures walk the arcs backwards: ascending IDs are the slow order.
        let up = sorted((1..=n).map(|i| contact(i - 1, i, 0, 0)).collect());
        let (old, old_visits) = latest_group(&up, n + 1, &[n], true);
        let (new, visits) = latest_group(&up, n + 1, &[n], false);
        assert_eq!(new, old);
        assert!(new.iter().all(Option::is_some));
        assert!(old_visits > n * n / 2);
        assert!(visits <= 2 * n, "{visits}");
    }

    #[test]
    fn settle_matches_repeated_passes() {
        let mut rng = Rng::new(34);
        for _ in 0..2000 {
            let n = 1 + rng.below(7) as usize;
            let group = sorted(
                (0..rng.below(12))
                    .map(|_| {
                        let (u, v) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
                        contact(u, v, 5, rng.below(2) as i64)
                    })
                    .collect(),
            );
            if group.is_empty() {
                continue;
            }
            let ready: Vec<usize> = (0..n).filter(|_| rng.below(3) == 0).collect();
            let (a, la, _) = earliest_group(&group, n, &ready, true);
            let (b, lb, _) = earliest_group(&group, n, &ready, false);
            assert_eq!((a, la), (b, lb), "{group:?} {ready:?}");
            let (a, _) = latest_group(&group, n, &ready, true);
            let (b, _) = latest_group(&group, n, &ready, false);
            assert_eq!(a, b, "{group:?} {ready:?}");
        }
    }
}
