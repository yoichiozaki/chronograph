//! Whether an update is still worth it.
//!
//! What a version derives anew costs a full evaluation as much as an update, so it is no reason to
//! stop. What it loses costs only the update something: it goes through the derivations that go,
//! where a full evaluation goes through those that stay. So an update gives up as soon as the losses
//! still to come are expected to cost more than a full evaluation. It also gives up if it reads as much
//! as one without finding anything.
//!
//! Costs are counted, not timed, so the decision depends on the versions alone. A cost is a number of
//! work units ([`Counters::work`]) and a weight for every fact that enters or leaves a persistent
//! relation by itself. The constants are round numbers that fit the times of ten programs on a grid of
//! batches (docs/performance.md, "When an update gives up").

use super::eval::{Counters, R, Stop};

/// The weight of a fact that a full evaluation writes to a recursive relation.
const WRITTEN: u64 = 4;
/// The weight of a fact that an update deletes, and perhaps puts back later.
const DELETED: u64 = 28;
/// The cost of a changed snapshot fact: finding the change and applying it.
const CHANGED: u64 = 20;
/// What a fact in doubt is supposed to cost before any was checked: a deletion and a little reading,
/// as in a plain closure. `SAMPLE` facts at this cost count with those that were checked. What a fact
/// costs in a full evaluation says nothing here: it may have a hundred derivations, of which a check
/// needs one.
const DOUBTED: u64 = DELETED + 8;
const SAMPLE: u64 = 64;
/// The facts that are not in doubt yet are expected once the losses have cost one part in `EVIDENCE` of
/// a full evaluation.
const EVIDENCE: u64 = 16;
/// The least cost of a full evaluation: no update gives up for less, however small the version is.
const FLOOR: u64 = 4096;

/// How many facts a version has.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sizes {
    /// All of them, those of snapshot relations included.
    pub(crate) facts: u64,
    /// Those of recursive relations, which a full evaluation writes one by one.
    pub(crate) recursive: u64,
    /// The other derived ones, which it writes at once.
    pub(crate) others: u64,
}

/// A full evaluation: its cost, the derivations it found and the facts it stored.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Evaluation {
    cost: u64,
    derivations: u64,
    facts: u64,
}

impl Evaluation {
    /// The evaluation of a version with these `sizes`, which counted `c`.
    pub(crate) fn new(c: &Counters, sizes: Sizes) -> Evaluation {
        let written = WRITTEN * sizes.recursive;
        Evaluation {
            cost: (c.work + written).saturating_sub(sizes.others),
            derivations: c.derivations,
            facts: sizes.facts,
        }
    }

    /// This evaluation, continued by an update that counted `c` and only added facts: it made the
    /// derivations that a full evaluation makes for the version `after` it and not for the one
    /// `before`. So an index that began with little learns what its facts cost. Only versions with
    /// more facts than were evaluated so far count, or facts that come and go again would count
    /// every time.
    pub(crate) fn continued(self, c: &Counters, before: Sizes, after: Sizes) -> Evaluation {
        if after.facts <= self.facts {
            return self;
        }
        let added = Sizes {
            facts: after.facts - before.facts,
            recursive: after.recursive - before.recursive,
            others: after.others - before.others,
        };
        let more = Evaluation::new(c, added);
        Evaluation {
            cost: self.cost.saturating_add(more.cost),
            derivations: self.derivations + more.derivations,
            facts: self.facts + more.facts,
        }
    }

    /// What an evaluation costs that stores `facts` facts, if a fact costs what it did in this one.
    fn cost(&self, facts: u64) -> u64 {
        mul_div(self.cost, facts, self.facts.max(1))
    }
}

/// What an update compares its losses with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Forecast {
    /// The last full evaluation in the index's history, with what updates added to it.
    pub(crate) full: Evaluation,
    /// The version that the update starts from.
    pub(crate) from: Sizes,
}

impl Forecast {
    /// The cost of a full evaluation once `lost` facts are gone and `gained` ones there. A unit for
    /// each fact, and the writing, is the least: the last one may have been of an empty version.
    fn after(&self, lost: u64, gained: u64) -> u64 {
        let facts = self.from.facts.saturating_sub(lost) + gained;
        let written = mul_div(WRITTEN * self.from.recursive, facts, self.from.facts.max(1));
        self.full.cost(facts).max(facts + written).max(FLOOR)
    }

    /// Why the changes of the snapshot relations are too many to start with an update. A fact that
    /// goes counts twice, since what was derived from it goes too.
    pub(crate) fn too_many(&self, deleted: u64, inserted: u64) -> Option<String> {
        (CHANGED * (2 * deleted + inserted) > self.after(deleted, inserted)).then(|| {
            format!(
                "applying {} changed snapshot facts ({deleted} deleted) is expected to cost more than \
                 a full evaluation (the version before has {} facts)",
                deleted + inserted,
                self.from.facts
            )
        })
    }
}

/// The search for the derivations that changed premises give or take. It starts with the premise, and a
/// full evaluation joins in an order of its own. Where that finds at once that nothing joins, an update
/// may read a whole relation for every change.
pub(crate) struct Search {
    /// The cost of a full evaluation of the version that the update starts from, and of a derivation
    /// in the last one.
    full: u64,
    derivation: u64,
    work: u64,
    found: u64,
}

impl Search {
    pub(crate) fn new(forecast: Forecast) -> Search {
        let last = forecast.full;
        Search {
            full: forecast.after(0, 0),
            derivation: (last.cost / last.derivations.max(1)).max(1),
            work: 0,
            found: 0,
        }
    }

    /// Counts a changed premise that took `work` units and gave `found` derivations, and stops the
    /// update once the search has read as much as a full evaluation in vain. A derivation may take
    /// twice as long as there: with programs whose rules are connected it was up to 1.8 times.
    pub(crate) fn go_on(&mut self, work: u64, found: u64) -> R<()> {
        self.work += work;
        self.found += found;
        if self.work > self.full + 2 * self.derivation * self.found {
            return Err(Stop::Rebuild(format!(
                "the search from the changed facts read more than a full evaluation in vain ({} units \
                 of work for {} derivations)",
                self.work, self.found
            )));
        }
        Ok(())
    }
}

/// The derivations that a relation of a counting stratum loses. They are found through the changes of
/// the premises, one after the other, together with those that it gains.
pub(crate) struct Losses {
    /// The cost of a full evaluation of the version that the update starts from.
    full: u64,
    /// The changed premises, and those done.
    changes: u64,
    done: u64,
    /// The work of finding the derivations lost.
    work: u64,
}

impl Losses {
    pub(crate) fn new(forecast: Forecast, changes: u64) -> Losses {
        Losses {
            full: forecast.after(0, 0),
            changes,
            done: 0,
            work: 0,
        }
    }

    /// Counts a changed premise that took `lost` units of work for derivations lost, and stops the
    /// update if those of the rest are expected to take more than a full evaluation. The derivations
    /// lost took that much work when they were made, too, so a full evaluation has it no more.
    pub(crate) fn go_on(&mut self, lost: u64) -> R<()> {
        self.done += 1;
        self.work += lost;
        // The changes are in order, so the first ones may be unlike the others. Another eighth of
        // them is supposed to lose nothing.
        let all = mul_div(self.work, self.changes, self.done + self.changes / 8);
        if all.saturating_sub(self.work) > self.full.saturating_sub(all).max(FLOOR) {
            return Err(Stop::Rebuild(format!(
                "undoing derivations is expected to cost more than a full evaluation ({} of {} \
                 changed premises took {} units of work)",
                self.done, self.changes, self.work
            )));
        }
        Ok(())
    }
}

/// The deletions of one recursive stratum: facts that lost a derivation are in doubt until they are
/// checked, and those that are deleted put others in doubt.
pub(crate) struct Deletions {
    forecast: Forecast,
    /// The facts of the stratum.
    facts: u64,
    /// The facts in doubt before the first was checked, and the counters then.
    first: u64,
    before: Counters,
}

impl Deletions {
    pub(crate) fn new(forecast: Forecast, facts: u64) -> Deletions {
        Deletions {
            forecast,
            facts,
            first: 0,
            before: Counters::default(),
        }
    }

    /// Stops the update if checking the `doubted` facts and those that will follow is expected to
    /// cost more than a full evaluation, now that `checked` facts are decided.
    pub(crate) fn go_on(&mut self, checked: u64, doubted: u64, c: &Counters) -> R<()> {
        if checked == 0 {
            (self.first, self.before) = (doubted, *c);
        }
        let deleted = c.overdeleted - self.before.overdeleted;
        // Most of this work is reading along a relation, which takes half as long as the average unit
        // of a full evaluation.
        let spent = (c.work - self.before.work) / 2 + DELETED * deleted;
        let whole = self.forecast.after(0, 0);
        let known = checked + doubted;
        let seen = checked + SAMPLE;
        // Each fact checked has put `brought / seen` others in doubt. If that goes on, as many follow
        // each of the rest, and as many again each of those. It dies down with the ranks, though: in
        // the end there are rarely more than twice as many as are known now. And the first facts tell
        // little. They have the lowest ranks and few derivations, so that most of them go, while
        // those after them may have many and stay.
        let brought = known - self.first;
        let more = if spent < whole / EVIDENCE {
            0
        } else if brought < seen {
            mul_div(doubted, brought, seen - brought)
        } else {
            u64::MAX
        };
        let all = known + more.min(known).min(self.facts.saturating_sub(known));
        // The rest costs what the others did on average, and is deleted like them.
        let rest = mul_div(spent + DOUBTED * SAMPLE, all - checked, seen);
        let left = self.forecast.after(mul_div(all, deleted + SAMPLE, seen), 0);
        // Whatever is expected, no more than the cost of a full evaluation is spent on losses.
        if rest > left || spent > whole {
            return Err(Stop::Rebuild(format!(
                "deleting facts of a recursive relation is expected to cost more than a full \
                 evaluation ({known} of its {} facts have lost a derivation so far)",
                self.facts
            )));
        }
        Ok(())
    }
}

/// `a * b / c`, rounded down.
fn mul_div(a: u64, b: u64, c: u64) -> u64 {
    u64::try_from(u128::from(a) * u128::from(b) / u128::from(c)).unwrap_or(u64::MAX)
}
