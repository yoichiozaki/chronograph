//! Incremental versions of whole-graph measures, following versions like the other indexes:
//! [`PageRankIndex`] (dynamic PageRank by residual push) and [`LocalIndex`] (any node-local
//! function, recomputed only around the changes).
//!
//! # Dynamic PageRank
//!
//! [`PageRankIndex`] maintains the PageRank of [`crate::pagerank`] (LDBC Graphalytics: uniform
//! teleport, dangling nodes spread evenly, weights ignored) as an estimate `x` with its residual
//! `r = b + d·x·P − x`, where `b = (1 − d)/n` and `P` is the random-walk matrix with uniform rows
//! for dangling nodes. Since the scores solve `π = b + d·π·P`, the error satisfies
//! `‖x − π‖₁ ≤ ‖r‖₁ / (1 − d)`. A version change alters `r` only at the out-neighbors of nodes
//! whose arcs changed, plus a uniform term (teleport and dangling mass shift when nodes or
//! dangling nodes come and go); *pushing* a node moves its residual into `x` and spreads
//! `d·r/out` to its out-neighbors (the forward push of Andersen et al. 2006 with signed residuals,
//! as in the dynamic algorithm of Zhang, Lofgren and Goel, KDD 2016). The index stores only the
//! non-uniform part of the residual: because `P` is stochastic, every residual sums to
//! `(1 − d)(1 − Σx)`, so the uniform part `u` follows from running sums of `x` and of the stored
//! part. It is folded in by rescaling: `Σ_k 1·(dP)^k = n·π/(1 − d)` gives
//! `π = (x + Σ_k r·(dP)^k) / c` with `c = 1 − n·u/(1 − d) = Σx + Σr/(1 − d)`, so `x` and `r` are
//! divided by `c`, kept as one lazy scale (`O(1)`). Computing `c` from those sums instead of
//! accumulating `u` keeps the fold accurate when it moves almost all the mass.
//!
//! The error bound is a certificate, not an estimate: besides the stored residual and the
//! remaining uniform part, it adds bounds on the rounding errors of every operation since the
//! residual was last computed from the scores (the exact errors of additions and products, by
//! TwoSum and TwoProduct), which `1/(1 − d)` amplifies when the damping approaches 1. Each update
//! pushes every touched node below `ε = tolerance · (1 − d) / (2n)`; when the certificate then
//! exceeds the tolerance, a cleanup recomputes the residual from the scores (`O(n + m)`) and
//! pushes every node (reported as `cleanup`). So `error_bound ≤ tolerance` always holds, and the
//! work of an update is proportional to the region the change disturbs.
//!
//! A self-loop returns the fraction `s = d·loops/out` of what is pushed, so a node is pushed in
//! closed form: `r/(1 − s)` moves to `x`. Other cycles only lose a factor `d` per round, which is
//! hopeless when `d` is very close to 1; a run stops as soon as the rounding errors alone exceed
//! half the tolerance, when the decay of `Σ|r|` over the last epoch predicts more than four times
//! the pushes left, or after `2²⁰` rounds' worth of pushes. A build then fails with
//! `NoConvergence`; an update rebuilds (`stats().reason` says why) and fails only if that does.
//!
//! # Local measures
//!
//! [`LocalIndex`] keeps one value per node of a function whose value at a node depends only on
//! the graph within `radius` hops of it (ignoring direction): node and edge existence, weights and
//! attributes. Moving to another version recomputes the function at the nodes within `radius`
//! hops of a change (in the old or the new version) and shares every other value.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::algorithms::portable::ln;
use crate::attrs::{Value, check_value};
use crate::cancel::{self, Ticker};
use crate::diff::{GraphDiff, ValueChange, changed_values, diff};
use crate::error::{Error, Result};
use crate::graph::{Neighbors, Snapshot};
use crate::pvec::{CopyStats, PVec};
use crate::sssp::UpdateMode;
use crate::symbols::Handle;

/// Handles of every node in ID order, so that results depend only on the content (handles
/// depend on the order in which the lineage first saw each ID).
fn handles(snapshot: &Snapshot) -> Vec<Handle> {
    snapshot.sorted_handles(&snapshot.names())
}

/// `(id, value)` for every present value, sorted by ID.
fn sorted_values<T: Clone>(snapshot: &Snapshot, values: &PVec<Option<T>>) -> Vec<(Arc<str>, T)> {
    let names = snapshot.names();
    snapshot
        .sorted_handles(&names)
        .into_iter()
        .filter_map(|h| {
            values
                .get(h as usize)
                .and_then(Option::as_ref)
                .map(|v| (names.arc(h), v.clone()))
        })
        .collect()
}

/// Statistics of one [`PageRankIndex`] build or update.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct PageRankStats {
    /// Why the update rebuilt (`None` otherwise): a version without nodes, or why the
    /// incremental attempt stopped.
    pub reason: Option<String>,
    /// Distinct nodes whose arcs, existence or residual changed directly (not the nodes that the
    /// pushes reach afterwards).
    pub touched_nodes: usize,
    /// Push operations, including those of an incremental attempt abandoned for a rebuild.
    pub pushes: u64,
    /// Whether a cleanup pass recomputed the residual and pushed every node.
    pub cleanup: bool,
}

/// Relative bound on the rounding error of one floating-point operation: twice the unit roundoff
/// of round-to-nearest, as a margin.
const ROUNDING: f64 = f64::EPSILON;

/// How many cleanups one build or update may run before giving up.
const CLEANUPS: usize = 3;

/// Why a build or update stopped before certifying its tolerance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    /// More pushes than the work limit allows.
    Limit,
    /// The decay of the residual predicted more than four times the pushes left.
    Stalled,
    /// The rounding errors alone exceeded half the tolerance, even right after recomputing the
    /// residual.
    Rounding,
    /// The uniform part of the residual could not be folded in (a factor that is not positive).
    Fold,
}

impl Stop {
    /// The rebuild reason when an update stops this way.
    fn reason(self) -> &'static str {
        match self {
            Stop::Limit => "the update exceeded its limit of pushes",
            Stop::Stalled => {
                "the residual decayed too slowly to converge within the limit of pushes"
            }
            Stop::Rounding => "the rounding errors exceeded half the tolerance",
            Stop::Fold => "the uniform part of the residual could not be folded in",
        }
    }
}

/// `a + b` and its exact rounding error: `a + b = sum + error` exactly (Knuth's TwoSum).
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let sum = a + b;
    let b_part = sum - a;
    (sum, (a - (sum - b_part)) + (b - b_part))
}

/// `a · b` and its exact rounding error (Dekker's TwoProduct with Veltkamp splitting; valid
/// without overflow or underflow).
fn two_product(a: f64, b: f64) -> (f64, f64) {
    fn split(a: f64) -> (f64, f64) {
        let c = 134_217_729.0 * a; // 2^27 + 1
        let high = c - (c - a);
        (high, a - high)
    }
    let product = a * b;
    let ((ah, al), (bh, bl)) = (split(a), split(b));
    (product, ((ah * bh - product) + ah * bl + al * bh) + al * bl)
}

/// `a · b / k` as computed (two roundings) and a bound on its distance from the exact value:
/// the exact errors of the product and of the quotient (whose remainder is representable).
fn part(a: f64, b: f64, k: usize) -> (f64, f64) {
    let k = k as f64;
    let product = a * b;
    let quotient = product / k;
    if a == 0.0 || b == 0.0 {
        return (quotient, 0.0);
    }
    let moderate = |x: f64| (1e-130..=1e130).contains(&x.abs());
    if !(moderate(a) && moderate(b)) {
        // The splitting is not exact near underflow or overflow: a relative bound instead.
        return (
            quotient,
            2.0 * ROUNDING * quotient.abs() + 2.0 * f64::from_bits(1),
        );
    }
    let (_, product_error) = two_product(a, b);
    let (back, back_error) = two_product(quotient, k);
    let remainder = (product - back) - back_error;
    (
        quotient,
        (product_error.abs() + remainder.abs()) / k * (1.0 + 4.0 * ROUNDING),
    )
}

/// `a / q` as computed and a bound on `|a − (a / q)·q|`, what the rounded quotient leaves over
/// (exact up to a relative `2⁻⁵⁰`: the remainder of a rounded quotient is representable).
fn divide(a: f64, q: f64) -> (f64, f64) {
    let quotient = a / q;
    if a == 0.0 {
        return (quotient, 0.0);
    }
    let moderate = |x: f64| (1e-130..=1e130).contains(&x.abs());
    if !(moderate(quotient) && moderate(q)) {
        return (quotient, 2.0 * ROUNDING * a.abs() + 2.0 * f64::from_bits(1));
    }
    let (back, back_error) = two_product(quotient, q);
    (
        quotient,
        ((a - back) - back_error).abs() * (1.0 + 4.0 * ROUNDING),
    )
}

/// A running sum with Neumaier compensation, accurate to a few units in the last place however
/// many terms it adds.
#[derive(Clone, Copy, Debug, Default)]
struct Sum {
    sum: f64,
    compensation: f64,
}

impl Sum {
    fn add(&mut self, v: f64) {
        let (sum, error) = two_sum(self.sum, v);
        self.sum = sum;
        self.compensation += error;
    }

    fn value(self) -> f64 {
        self.sum + self.compensation
    }
}

/// The estimate of one version with everything its certificate needs (see the [module
/// documentation](self)). Values are stored divided by `scale`.
#[derive(Clone)]
struct Estimate {
    /// Scores and the stored (non-uniform) part of their residual, per handle.
    x: PVec<Option<f64>>,
    r: PVec<Option<f64>>,
    scale: f64,
    /// Exact running sums of the stored scores, of those of the dangling nodes, of the stored
    /// residuals and of their absolute values.
    mass: Sum,
    dangling: Sum,
    residual: Sum,
    absolute: Sum,
    /// Bounds on the rounding errors since the residual was last computed from the scores (in
    /// stored units): on the L1 distance of the exact residual of an ideal estimate from the
    /// stored residual plus its uniform part (`drift`), and of the scores from that ideal
    /// estimate (`score_drift`).
    drift: f64,
    score_drift: f64,
}

impl Estimate {
    fn new() -> Self {
        Estimate {
            x: PVec::new(),
            r: PVec::new(),
            scale: 1.0,
            mass: Sum::default(),
            dangling: Sum::default(),
            residual: Sum::default(),
            absolute: Sum::default(),
            drift: 0.0,
            score_drift: 0.0,
        }
    }

    /// `n·u`, the uniform part of the residual times the node count: the residual of any
    /// estimate sums to `(1 − d)(1 − Σx)`, and its stored part to `Σr`.
    fn uniform(&self, d: f64) -> f64 {
        (1.0 - d) * (1.0 - self.scale * self.mass.value()) - self.scale * self.residual.value()
    }

    /// A bound on the distance of [`Estimate::uniform`] from the exact `n·u` (rounding of the
    /// formula, of the scores and of the residual).
    fn uniform_error(&self, d: f64) -> f64 {
        let (s, t) = (self.scale, 1.0 - d);
        let mass = s * self.mass.value();
        4.0 * ROUNDING * (t * (1.0 + mass.abs()) + (s * self.residual.value()).abs())
            + s * (self.drift + t * self.score_drift)
    }

    /// Guaranteed L1 distance of the scores (`scale · x`, rounded) from PageRank: `‖x − π‖₁ ≤
    /// ‖b + d·x·P − x‖₁ / (1 − d)` with the exact residual bounded by its stored part, its
    /// uniform part and the rounding bounds.
    fn certificate(&self, n: usize, d: f64) -> f64 {
        if n == 0 {
            return 0.0;
        }
        let s = self.scale;
        let residual = s * self.absolute.value().max(0.0)
            + self.uniform(d).abs()
            + self.uniform_error(d)
            + s * self.drift;
        let bound = residual / (1.0 - d)
            + s * self.score_drift
            + 4.0 * ROUNDING * (s * self.mass.value()).abs();
        if bound.is_nan() {
            f64::INFINITY
        } else {
            bound * (1.0 + 16.0 * ROUNDING)
        }
    }

    /// The part of [`Estimate::certificate`] due to rounding errors alone, which pushing cannot
    /// reduce (only recomputing the residual can).
    fn rounding(&self, d: f64) -> f64 {
        let (s, t) = (self.scale, 1.0 - d);
        s * (2.0 * self.drift + t * self.score_drift) / t + s * self.score_drift
    }
}

/// Dynamic PageRank (see the [module documentation](self)). Cloning is `O(1)`.
#[derive(Clone)]
pub struct PageRankIndex {
    snapshot: Snapshot,
    damping: f64,
    tolerance: f64,
    estimate: Arc<Estimate>,
    mode: UpdateMode,
    stats: PageRankStats,
}

impl std::fmt::Debug for PageRankIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageRankIndex")
            .field("version_id", &self.snapshot.version_id())
            .field("mode", &self.mode)
            .field("error_bound", &self.error_bound())
            .finish()
    }
}

/// Mutable push state of one build or update.
struct Push<'s> {
    snapshot: &'s Snapshot,
    d: f64,
    est: Estimate,
    pushes: u64,
    copies: CopyStats,
}

impl<'s> Push<'s> {
    fn get(v: &PVec<Option<f64>>, h: Handle) -> f64 {
        v.get(h as usize).copied().flatten().unwrap_or(0.0)
    }

    /// Adds `delta` to the stored residual of `h`, accounting for the rounding of the sum;
    /// returns the new value.
    fn add_residual(&mut self, h: Handle, delta: f64) -> f64 {
        let est = &mut self.est;
        let before = Self::get(&est.r, h);
        let (after, error) = two_sum(before, delta);
        est.drift += error.abs();
        est.r.set(h as usize, Some(after), &mut self.copies);
        est.residual.add(delta);
        est.residual.add(-error);
        est.absolute.add(after.abs());
        est.absolute.add(-before.abs());
        after
    }

    /// Adds `delta` to the stored score of `h` (`dangling`: a node without out-arcs).
    fn add_score(&mut self, h: Handle, delta: f64, dangling: bool) {
        let est = &mut self.est;
        let before = Self::get(&est.x, h);
        let (after, error) = two_sum(before, delta);
        est.score_drift += error.abs();
        est.x.set(h as usize, Some(after), &mut self.copies);
        est.mass.add(delta);
        est.mass.add(-error);
        if dangling {
            est.dangling.add(delta);
            est.dangling.add(-error);
        }
    }

    fn certificate(&self) -> f64 {
        self.est.certificate(self.snapshot.node_count(), self.d)
    }

    /// The push threshold in stored units: residuals at most `tolerance · (1 − d) / (2n)`
    /// everywhere keep the certificate within half the tolerance.
    fn threshold(&self, tolerance: f64) -> f64 {
        let n = self.snapshot.node_count().max(1) as f64;
        tolerance * (1.0 - self.d) / (2.0 * n) / self.est.scale
    }

    /// Recomputes the sums and the residual of every node from the scores (`O(n + m)`), which
    /// resets the rounding bounds to those of this computation.
    fn recompute(&mut self, all: &[Handle]) {
        let ticker = Ticker::new();
        let snapshot = self.snapshot;
        let state = snapshot.state();
        let d = self.d;
        let n = all.len() as f64;
        let (mut mass, mut dangling) = (Sum::default(), Sum::default());
        for &h in all {
            ticker.tick();
            let xh = Self::get(&self.est.x, h);
            mass.add(xh);
            if state.out(h).is_empty() {
                dangling.add(xh);
            }
        }
        // The uniform level b + d·D/n in stored units. Its rounding is the same at every node:
        // a uniform error, which the uniform part implied by the sums absorbs.
        let level = (1.0 - d) / n / self.est.scale + d * dangling.value() / n;
        let mut drift = 0.0;
        let mut inflow: HashMap<Handle, f64> = HashMap::with_capacity(all.len());
        for &u in all {
            ticker.tick();
            let out = state.out(u);
            if out.is_empty() {
                continue;
            }
            let (share, error) = part(d, Self::get(&self.est.x, u), out.len());
            drift += error * out.len() as f64;
            for a in out.iter() {
                let slot = inflow.entry(a.node).or_insert(0.0);
                let (sum, error) = two_sum(*slot, share);
                *slot = sum;
                drift += error.abs();
            }
        }
        let (mut residual, mut absolute) = (Sum::default(), Sum::default());
        let mut r = PVec::new();
        for &h in all {
            ticker.tick();
            let into = inflow.get(&h).copied().unwrap_or(0.0);
            let (partial, first) = two_sum(level, into);
            let (value, second) = two_sum(partial, -Self::get(&self.est.x, h));
            drift += first.abs() + second.abs();
            r.set(h as usize, Some(value), &mut self.copies);
            residual.add(value);
            absolute.add(value.abs());
        }
        let est = &mut self.est;
        est.r = r;
        est.mass = mass;
        est.dangling = dangling;
        est.residual = residual;
        est.absolute = absolute;
        est.drift = drift;
        est.score_drift = 0.0;
    }

    /// Pushes the `initial` nodes (and whatever they activate) until every residual this call
    /// touched is at most the threshold for `tolerance · strictness`, folding the uniform part
    /// of the residual in by rescaling. `Ok(false)` if it stopped early because the rounding
    /// errors alone exceed half of `tolerance`; [`Stop::Limit`] once the pushes exceed `limit`,
    /// [`Stop::Stalled`] as soon as the decay of the residual over the last epoch (as many
    /// pushes as the graph has nodes and edges) predicts more than four times the pushes left.
    fn run(
        &mut self,
        initial: impl IntoIterator<Item = Handle>,
        tolerance: f64,
        strictness: f64,
        limit: u64,
    ) -> std::result::Result<bool, Stop> {
        let ticker = Ticker::new();
        let snapshot = self.snapshot;
        let state = snapshot.state();
        let d = self.d;
        let n = snapshot.node_count() as f64;
        let epoch = (snapshot.node_count() + snapshot.edge_count()).max(64) as u64;
        let mut queue: VecDeque<Handle> = VecDeque::new();
        let mut queued: HashSet<Handle> = HashSet::new();
        let mut touched: Vec<Handle> = Vec::new();
        let mut seen: HashSet<Handle> = HashSet::new();
        for h in initial {
            if seen.insert(h) {
                touched.push(h);
            }
            if queued.insert(h) {
                queue.push_back(h);
            }
        }
        let mut sorted = touched.len();
        loop {
            let eps = self.threshold(tolerance * strictness);
            // Pushes never increase Σ|r| (each removes |r_v| and spreads at most d·|r_v|).
            let mut epoch_start = (self.pushes, self.est.absolute.value());
            let mut rounding_limit = false;
            while let Some(h) = queue.pop_front() {
                ticker.tick();
                queued.remove(&h);
                let rv = Self::get(&self.est.r, h);
                if rv.abs() <= eps {
                    continue;
                }
                if self.pushes >= limit {
                    return Err(Stop::Limit);
                }
                let next = self.pushes + 1;
                if next - epoch_start.0 >= epoch {
                    let now = self.est.absolute.value();
                    let target = n * eps;
                    if epoch_start.1 > 0.0 && now > target {
                        let decay = ln(now / epoch_start.1);
                        let needed = if decay < 0.0 {
                            epoch as f64 * ln(target / now) / decay
                        } else {
                            f64::INFINITY
                        };
                        if needed > 4.0 * (limit - next) as f64 {
                            return Err(Stop::Stalled);
                        }
                    }
                    epoch_start = (next, now);
                }
                self.pushes = next;
                self.est.r.set(h as usize, Some(0.0), &mut self.copies);
                self.est.residual.add(-rv);
                self.est.absolute.add(-rv.abs());
                let out = state.out(h);
                let loops = out.iter().filter(|a| a.node == h).count();
                // A self-loop returns s = d·loops/out of whatever is pushed: push rv/(1 − s) at
                // once, the sum of the geometric series of repeated pushes.
                let moved = if loops == 0 {
                    rv
                } else {
                    let (s, s_error) = part(d, loops as f64, out.len());
                    let (q, q_error) = two_sum(1.0, -s);
                    let (moved, left) = divide(rv, q);
                    self.est.drift += left + moved.abs() * (q_error.abs() + s_error);
                    moved
                };
                // A dangling node spreads evenly: a uniform residual, implied by the sums.
                self.add_score(h, moved, out.is_empty());
                if out.len() > loops {
                    let (share, error) = part(d, moved, out.len());
                    self.est.drift += error * (out.len() - loops) as f64;
                    for a in out.iter().filter(|a| a.node != h) {
                        let value = self.add_residual(a.node, share);
                        if seen.insert(a.node) {
                            touched.push(a.node);
                        }
                        if value.abs() > eps && queued.insert(a.node) {
                            queue.push_back(a.node);
                        }
                    }
                }
                if self.est.rounding(d) > tolerance / 2.0 {
                    // Fold before cleanup so recompute does not spread the uniform part again.
                    rounding_limit = true;
                    break;
                }
            }
            // Fold the uniform part u in: since Σ_k 1·(dP)^k = n·π/(1 − d), the scores are
            // (x + Σ_k r·(dP)^k) / c with c = 1 − n·u/(1 − d) = Σx + Σr/(1 − d).
            if self.est.uniform(d) == 0.0 {
                return Ok(!rounding_limit);
            }
            let est = &mut self.est;
            let c = est.scale * (est.mass.value() + est.residual.value() / (1.0 - d));
            if !(c.is_finite() && c > 0.0) {
                return Err(Stop::Fold);
            }
            est.scale /= c;
            if rounding_limit {
                return Ok(false);
            }
            // Rescaling grows the residuals by the same factor; recheck the touched nodes.
            let eps = self.threshold(tolerance * strictness);
            if touched.len() != sorted {
                let names = snapshot.names();
                touched.sort_unstable_by(|a, b| names.get(*a).cmp(names.get(*b)));
                sorted = touched.len();
            }
            for &h in &touched {
                if Self::get(&self.est.r, h).abs() > eps && queued.insert(h) {
                    queue.push_back(h);
                }
            }
            if queue.is_empty() {
                return Ok(true);
            }
        }
    }

    /// Pushes `initial` below the threshold; while the certificate then exceeds `tolerance`,
    /// cleans up (recomputes the residual from the scores and pushes every node with a
    /// stricter threshold), at most [`CLEANUPS`] times. Returns whether a cleanup ran;
    /// [`Stop::Rounding`] when even right after recomputing the residual the rounding errors of
    /// the pushes alone exceed half the tolerance (damping too close to 1 for it).
    fn settle(
        &mut self,
        initial: Vec<Handle>,
        tolerance: f64,
        limit: u64,
    ) -> std::result::Result<bool, Stop> {
        if self.run(initial, tolerance, 1.0, limit)? && self.certificate() <= tolerance {
            return Ok(false);
        }
        let all = handles(self.snapshot);
        let mut strictness = 1.0;
        for _ in 0..CLEANUPS {
            self.recompute(&all);
            if !self.run(all.iter().copied(), tolerance, strictness, limit)? {
                break;
            }
            if self.certificate() <= tolerance {
                return Ok(true);
            }
            strictness /= 4.0;
        }
        Err(Stop::Rounding)
    }
}

impl PageRankIndex {
    /// Builds the index (mode `Build`): scores within `tolerance` (L1) of PageRank with
    /// `damping` in `[0, 1)`. `InvalidArgument` for other parameters (`tolerance > 0`);
    /// `NoConvergence` if the certificate cannot reach the tolerance within the work limit.
    pub fn build(snapshot: &Snapshot, damping: f64, tolerance: f64) -> Result<PageRankIndex> {
        let ticker = Ticker::new();
        if !(damping.is_finite() && (0.0..1.0).contains(&damping)) {
            return Err(Error::InvalidArgument(format!(
                "damping must lie in [0, 1) for a PageRank index, got {damping}"
            )));
        }
        if !(tolerance.is_finite() && tolerance > 0.0) {
            return Err(Error::InvalidArgument(format!(
                "tolerance must be finite and positive, got {tolerance}"
            )));
        }
        let all = handles(snapshot);
        let n = all.len();
        let mut index = PageRankIndex {
            snapshot: snapshot.clone(),
            damping,
            tolerance,
            estimate: Arc::new(Estimate::new()),
            mode: UpdateMode::Build,
            stats: PageRankStats::default(),
        };
        if n == 0 {
            return Ok(index);
        }
        let mut push = Push {
            snapshot,
            d: damping,
            est: Estimate::new(),
            pushes: 0,
            copies: CopyStats::default(),
        };
        let start = 1.0 / n as f64;
        for &h in &all {
            ticker.tick();
            push.est.x.set(h as usize, Some(start), &mut push.copies);
        }
        push.recompute(&all);
        let limit = push_limit(snapshot, damping, tolerance);
        if push.settle(all, tolerance, limit).is_err() {
            return Err(Error::NoConvergence(push.pushes.min(u32::MAX as u64) as u32));
        }
        index.finish(push, n, true);
        Ok(index)
    }

    fn finish(&mut self, push: Push<'_>, touched: usize, cleanup: bool) {
        self.estimate = Arc::new(push.est);
        self.stats = PageRankStats {
            reason: None,
            touched_nodes: touched,
            pushes: push.pushes,
            cleanup,
        };
    }

    /// The index for `target`, any version of the same lineage (`UnrelatedLineage` otherwise):
    /// updated incrementally from the changes between the two versions (mode `Incremental`), or
    /// rebuilt (mode `Rebuild`, with a reason) when a version has no nodes or the update stops
    /// before certifying the tolerance; the pushes of that attempt count in the rebuild's stats.
    pub fn at(&self, target: &Snapshot) -> Result<PageRankIndex> {
        if self.snapshot.same_version(target) {
            return Ok(self.clone());
        }
        let changes = diff(&self.snapshot, target)?;
        let (old, new) = (&self.snapshot, target);
        if old.node_count() == 0 {
            return self.rebuild(
                target,
                "the previous version has no nodes",
                new.node_count(),
                0,
            );
        }
        if new.node_count() == 0 {
            return self.rebuild(
                target,
                "the target version has no nodes",
                old.node_count(),
                0,
            );
        }
        if changes.added_nodes.is_empty()
            && changes.removed_nodes.is_empty()
            && changes.added_edges.is_empty()
            && changes.removed_edges.is_empty()
        {
            return Ok(Self {
                snapshot: target.clone(),
                mode: UpdateMode::Incremental,
                stats: PageRankStats::default(),
                ..self.clone()
            });
        }
        match self.update(&changes, target) {
            Ok(index) => Ok(index),
            Err((stop, touched, pushes)) => self.rebuild(target, stop.reason(), touched, pushes),
        }
    }

    fn rebuild(
        &self,
        target: &Snapshot,
        reason: &str,
        touched: usize,
        pushes: u64,
    ) -> Result<PageRankIndex> {
        let mut rebuilt = PageRankIndex::build(target, self.damping, self.tolerance)?;
        rebuilt.mode = UpdateMode::Rebuild;
        rebuilt.stats.reason = Some(reason.to_string());
        rebuilt.stats.touched_nodes = touched;
        rebuilt.stats.pushes += pushes;
        Ok(rebuilt)
    }

    /// The incremental update, or why it stopped, the direct count and the pushes it took.
    fn update(
        &self,
        changes: &GraphDiff,
        target: &Snapshot,
    ) -> std::result::Result<PageRankIndex, (Stop, usize, u64)> {
        let ticker = Ticker::new();
        let (old, new) = (&self.snapshot, target);
        let d = self.damping;
        let n = old.node_count() as f64;
        let (os, ns) = (old.state(), new.state());
        let mut push = Push {
            snapshot: new,
            d,
            est: Estimate::clone(&self.estimate),
            pushes: 0,
            copies: CopyStats::default(),
        };
        // An added node starts at x = 0 with the old uniform level b + d·D/n − u as residual
        // (plus the shares of its in-arcs, below): the level the stored residuals are relative
        // to, so the uniform change of a new node count or dangling mass stays implicit.
        let (level, level_error) = {
            let est = &push.est;
            let s = est.scale;
            let teleport = (1.0 - d) / n;
            let spread = d * s * est.dangling.value() / n;
            let uniform = est.uniform(d) / n;
            let error = 4.0 * ROUNDING * (teleport + spread.abs() + uniform.abs())
                + est.uniform_error(d) / n;
            let level = (teleport + spread - uniform) / s;
            (level, error / s + 2.0 * ROUNDING * level.abs())
        };
        // Nodes whose out-arcs changed (both endpoints if undirected), in ID order like every
        // list below, so that the result depends only on the versions.
        let names = new.names();
        let by_id = |a: &Handle, b: &Handle| names.get(*a).cmp(names.get(*b));
        let mut rows: Vec<Handle> = Vec::new();
        let directed = new.is_directed();
        for (u, v, _) in changes.added_edges.iter().chain(&changes.removed_edges) {
            for (id, tail) in [(u, true), (v, false)] {
                if (tail || !directed)
                    && let Some(h) = old.find(id).or_else(|| new.find(id))
                {
                    rows.push(h);
                }
            }
        }
        rows.sort_unstable_by(by_id);
        rows.dedup();
        let row_set: HashSet<Handle> = rows.iter().copied().collect();
        let added: Vec<Handle> = changes
            .added_nodes
            .iter()
            .filter_map(|id| new.find(id))
            .collect();
        let removed: Vec<Handle> = changes
            .removed_nodes
            .iter()
            .filter_map(|id| old.find(id))
            .collect();
        if !rows.is_empty() {
            // The shares below use the stored scores: make them the ideal estimate the residual
            // describes, whose residual moves by at most (1 + d) times the distance.
            push.est.drift += (1.0 + d) * push.est.score_drift;
            push.est.score_drift = 0.0;
        }
        // A row u gives d·x_u/out to each out-neighbor, or spreads x_u evenly if dangling.
        let mut sparse: HashMap<Handle, f64> = HashMap::new();
        for &u in &rows {
            ticker.tick();
            let xu = Push::get(&push.est.x, u);
            for (state, sign) in [(os, -1.0), (ns, 1.0)] {
                if !state.contains(u) {
                    continue;
                }
                let out = state.out(u);
                if out.is_empty() {
                    push.est.dangling.add(sign * xu);
                    continue;
                }
                let (share, error) = part(d, xu, out.len());
                let share = sign * share;
                push.est.drift += error * out.len() as f64;
                for a in out.iter() {
                    let slot = sparse.entry(a.node).or_insert(0.0);
                    let (sum, error) = two_sum(*slot, share);
                    *slot = sum;
                    push.est.drift += error.abs();
                }
            }
        }
        for &h in &removed {
            let (xh, rh) = (Push::get(&push.est.x, h), Push::get(&push.est.r, h));
            // Removed nodes without arcs may still have been dangling.
            if !row_set.contains(&h) && os.out(h).is_empty() {
                push.est.dangling.add(-xh);
            }
            push.est.mass.add(-xh);
            push.est.residual.add(-rh);
            push.est.absolute.add(-rh.abs());
            push.est.x.set(h as usize, None, &mut push.copies);
            push.est.r.set(h as usize, None, &mut push.copies);
        }
        let mut queue: Vec<Handle> = Vec::new();
        for &h in &added {
            push.est.x.set(h as usize, Some(0.0), &mut push.copies);
            push.est.r.set(h as usize, Some(0.0), &mut push.copies);
            push.add_residual(h, level);
            push.est.drift += level_error;
            queue.push(h);
        }
        // Nodes changed directly: changed rows, added and removed nodes, and every node whose
        // residual the row changes moved (pushes they trigger are counted separately).
        let mut direct: HashSet<Handle> =
            rows.iter().chain(&added).chain(&removed).copied().collect();
        queue.extend(sparse.keys().copied().filter(|&h| ns.contains(h)));
        queue.sort_unstable_by(by_id);
        queue.dedup();
        for &h in &queue {
            ticker.tick();
            if let Some(&delta) = sparse.get(&h) {
                push.add_residual(h, delta);
                if delta != 0.0 {
                    direct.insert(h);
                }
            }
        }
        let touched = direct.len();
        let limit = push_limit(new, d, self.tolerance);
        let cleanup = push
            .settle(queue, self.tolerance, limit)
            .map_err(|stop| (stop, touched, push.pushes))?;
        let mut index = PageRankIndex {
            snapshot: new.clone(),
            damping: d,
            tolerance: self.tolerance,
            estimate: Arc::new(Estimate::new()),
            mode: UpdateMode::Incremental,
            stats: PageRankStats::default(),
        };
        index.finish(push, touched, cleanup);
        Ok(index)
    }

    /// Score of `node` (`None` if absent). `O(log n)`.
    pub fn score(&self, node: &str) -> Option<f64> {
        let h = self.snapshot.find(node)?;
        Some(self.estimate.scale * Push::get(&self.estimate.x, h))
    }

    /// Every score, sorted by node ID. `O(n log n)`.
    pub fn scores(&self) -> Vec<(Arc<str>, f64)> {
        sorted_values(&self.snapshot, &self.estimate.x)
            .into_iter()
            .map(|(id, x)| (id, x * self.estimate.scale))
            .collect()
    }

    /// Guaranteed bound on the L1 distance of [`PageRankIndex::scores`] from the exact PageRank,
    /// at most the tolerance. It covers the rounding errors of the computation.
    pub fn error_bound(&self) -> f64 {
        self.estimate
            .certificate(self.snapshot.node_count(), self.damping)
    }

    /// The damping factor.
    pub fn damping(&self) -> f64 {
        self.damping
    }

    /// The tolerance (L1 error bound) the index maintains.
    pub fn tolerance(&self) -> f64 {
        self.tolerance
    }

    /// The snapshot the scores describe.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// How this index was produced.
    pub fn mode(&self) -> UpdateMode {
        self.mode
    }

    /// Work done by the last build or update.
    pub fn stats(&self) -> PageRankStats {
        self.stats.clone()
    }
}

/// Most rounds of pushes one build or update may take (see [`push_limit`]).
const MAX_ROUNDS: f64 = 1_048_576.0;

/// The pushes one build or update may take before failing with `NoConvergence`: four times the
/// size of the graph for every round the slowest decay of the residual (by `d` per round) needs
/// to reach the threshold, but at most [`MAX_ROUNDS`] rounds and `10¹²` pushes. With a damping
/// factor within about `10⁻⁵` of 1, a graph with cycles needs more and fails instead of running
/// for hours.
fn push_limit(snapshot: &Snapshot, damping: f64, tolerance: f64) -> u64 {
    let size = (snapshot.node_count() + snapshot.edge_count() + 1) as f64;
    let rounds = (ln(tolerance * (1.0 - damping) / 4.0) / ln(damping.max(1e-3))).abs() + 8.0;
    (size * rounds.min(MAX_ROUNDS) * 4.0).min(1e12) as u64
}

/// Statistics of one [`LocalIndex`] build or update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LocalStats {
    /// Nodes changed directly (added, removed, endpoints of changed edges, nodes or edges whose
    /// attributes changed).
    pub seeds: usize,
    /// Nodes whose value was (re)computed.
    pub recomputed: usize,
    /// Nodes whose value was dropped with the node.
    pub removed: usize,
}

/// One value per node of a local function, maintained along versions (see the [module
/// documentation](self)). Cloning is `O(1)`.
#[derive(Clone)]
pub struct LocalIndex {
    snapshot: Snapshot,
    radius: usize,
    values: PVec<Option<Value>>,
    mode: UpdateMode,
    stats: LocalStats,
}

impl std::fmt::Debug for LocalIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalIndex")
            .field("version_id", &self.snapshot.version_id())
            .field("radius", &self.radius)
            .field("mode", &self.mode)
            .field("stats", &self.stats)
            .finish()
    }
}

/// Nodes within `radius` hops of `seeds` in `snapshot`, ignoring direction.
fn ball(snapshot: &Snapshot, seeds: &[Handle], radius: usize, out: &mut HashSet<Handle>) {
    let ticker = Ticker::new();
    let state = snapshot.state();
    let directed = snapshot.is_directed();
    let mut frontier: Vec<Handle> = seeds
        .iter()
        .copied()
        .filter(|&h| state.contains(h))
        .collect();
    let mut seen: HashSet<Handle> = frontier.iter().copied().collect();
    out.extend(frontier.iter().copied());
    // An empty frontier stays empty: stop there, so the work never depends on `radius` beyond
    // the eccentricity of the seeds (any radius, up to `usize::MAX`, is valid).
    for _ in 0..radius {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for &h in &frontier {
            ticker.tick();
            let around = state.out(h).iter().chain(if directed {
                state.inc(h)
            } else {
                Neighbors::EMPTY
            });
            for a in around {
                if seen.insert(a.node) {
                    next.push(a.node);
                }
            }
        }
        out.extend(next.iter().copied());
        frontier = next;
    }
}

/// `value`, if an attribute could hold it or it is null (no value for the node).
fn storable<E: From<Error>>(value: Value) -> std::result::Result<Value, E> {
    if !value.is_null() {
        check_value(&value)?;
    }
    Ok(value)
}

impl LocalIndex {
    /// Builds the index: `f(snapshot, node)` for every node, which must depend only on the graph
    /// within `radius` hops of the node (ignoring direction). An error from `f` aborts, and so
    /// does a value that nests deeper than [`crate::MAX_VALUE_DEPTH`] levels
    /// (`InvalidArgument`), as for attributes; [`Value::Null`] is a value here.
    pub fn build<E: From<Error>>(
        snapshot: &Snapshot,
        radius: usize,
        mut f: impl FnMut(&Snapshot, &str) -> std::result::Result<Value, E>,
    ) -> std::result::Result<LocalIndex, E> {
        let names = snapshot.names();
        let mut values = PVec::new();
        let mut copies = CopyStats::default();
        let all = snapshot.sorted_handles(&names);
        for &h in &all {
            cancel::check(); // `f` may take any time.
            let v = storable::<E>(f(snapshot, names.get(h))?)?;
            values.set(h as usize, Some(v), &mut copies);
        }
        Ok(LocalIndex {
            snapshot: snapshot.clone(),
            radius,
            values,
            mode: UpdateMode::Build,
            stats: LocalStats {
                seeds: all.len(),
                recomputed: all.len(),
                removed: 0,
            },
        })
    }

    /// The index for `target` (any version of the same lineage): `f` is called again only for
    /// the nodes within the radius of a change, in ID order; every other value is shared.
    /// `f` must be the function the index was built with; it fails as in [`LocalIndex::build`],
    /// which leaves this index as it is.
    pub fn at<E: From<Error>>(
        &self,
        target: &Snapshot,
        mut f: impl FnMut(&Snapshot, &str) -> std::result::Result<Value, E>,
    ) -> std::result::Result<LocalIndex, E> {
        if self.snapshot.same_version(target) {
            return Ok(self.clone());
        }
        let changes = diff(&self.snapshot, target)?;
        let (old, new) = (&self.snapshot, target);
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        ids.extend(changes.added_nodes.iter().map(|s| &**s));
        ids.extend(changes.removed_nodes.iter().map(|s| &**s));
        for (u, v, _) in changes.added_edges.iter().chain(&changes.removed_edges) {
            ids.extend([&**u, &**v]);
        }
        for (u, v, ..) in &changes.weight_changes {
            ids.extend([&**u, &**v]);
        }
        ids.extend(changes.node_attr_changes.iter().map(|c| &*c.0));
        for c in &changes.edge_attr_changes {
            ids.extend([&*c.0, &*c.1]);
        }
        let seeds_old: Vec<Handle> = ids.iter().filter_map(|id| old.find(id)).collect();
        let seeds_new: Vec<Handle> = ids.iter().filter_map(|id| new.find(id)).collect();
        let mut affected: HashSet<Handle> = HashSet::new();
        ball(old, &seeds_old, self.radius, &mut affected);
        ball(new, &seeds_new, self.radius, &mut affected);
        let names = new.names();
        let mut ordered: Vec<Handle> = affected.into_iter().collect();
        ordered.sort_by(|a, b| names.get(*a).cmp(names.get(*b)));
        let mut values = self.values.clone();
        let mut copies = CopyStats::default();
        let (mut recomputed, mut removed) = (0, 0);
        for h in ordered {
            cancel::check();
            if new.state().contains(h) {
                let v = storable::<E>(f(new, names.get(h))?)?;
                values.set(h as usize, Some(v), &mut copies);
                recomputed += 1;
            } else if values.get(h as usize).is_some_and(Option::is_some) {
                values.set(h as usize, None, &mut copies);
                removed += 1;
            }
        }
        Ok(LocalIndex {
            snapshot: new.clone(),
            radius: self.radius,
            values,
            mode: UpdateMode::Incremental,
            stats: LocalStats {
                seeds: ids.len(),
                recomputed,
                removed,
            },
        })
    }

    /// Value of `node` (`None` if absent). `O(log n)`.
    pub fn value(&self, node: &str) -> Option<Value> {
        let h = self.snapshot.find(node)?;
        self.values.get(h as usize).cloned().flatten()
    }

    /// Every value, sorted by node ID. `O(n log n)`.
    pub fn values(&self) -> Vec<(Arc<str>, Value)> {
        sorted_values(&self.snapshot, &self.values)
    }

    /// The nodes whose value differs from `self` to `other`: `(node, old, new)` for the nodes of
    /// both versions, sorted by ID. The indexes may describe any two versions of one lineage
    /// (siblings included; `UnrelatedLineage` otherwise); that both hold the values of the same
    /// function is not checked. Cost: the regions of the trie that the indexes do not share (all
    /// of it when they were built separately).
    pub fn diff(&self, other: &LocalIndex) -> Result<Vec<ValueChange<Value>>> {
        let old = (&self.snapshot, &self.values);
        let new = (&other.snapshot, &other.values);
        changed_values(old, new, |v| v.cloned().flatten().unwrap_or(Value::Null))
    }

    /// The radius the index assumes.
    pub fn radius(&self) -> usize {
        self.radius
    }

    /// The snapshot the values describe.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// How this index was produced.
    pub fn mode(&self) -> UpdateMode {
        self.mode
    }

    /// Work done by the last build or update.
    pub fn stats(&self) -> LocalStats {
        self.stats
    }
}
