//! DISTINCT and aggregation retain the occurrences of each group in cursor order. A group
//! appears where its first member does; losing that member can move a row without changing it.

use super::*;
use crate::sparql::algebra::{Agg, CExpr, Over};
use crate::sparql::ast::AggFunc;

type Aggregates<'a> = (&'a [Slot], &'a [(Slot, Agg)]);

/// The non-distinct counts of variables that have to be kept beside the group size.
/// Other aggregate lists use the ordinary evaluator on the affected groups instead.
fn counted(aggs: &[(Slot, Agg)]) -> Option<Slots> {
    let mut slots = Slots::new();
    for (_, agg) in aggs {
        match &agg.over {
            Over::Solutions(_) if !agg.distinct => {}
            Over::Values(CExpr::Var(s)) if agg.func == AggFunc::Count && !agg.distinct => {
                slots.insert(*s);
            }
            _ => return None,
        }
    }
    Some(slots)
}

fn representative(group: &Rows, global: bool) -> Option<Key> {
    if global {
        Some(Arc::new(Position::Row(0)))
    } else {
        group.0.first().map(|(k, _)| k.clone())
    }
}

impl Machine<'_, '_, '_> {
    pub(super) fn group(
        &mut self,
        input: Stream,
        aggregate: Option<Aggregates<'_>>,
    ) -> Try<Stream> {
        let mut l = self.layer();
        let mut d = Delta::default();
        let global = aggregate.is_some_and(|(keys, _)| keys.is_empty());
        let columns = aggregate.and_then(|(_, aggs)| counted(aggs));
        let mut touched = BTreeSet::new();
        if global && self.old.is_none() {
            touched.insert(Values::default());
        }
        for key in l.watches.dirty(self.edits, self.w)? {
            if let Position::Group(v) = &*key {
                touched.insert(v.clone());
            }
        }
        let old = l.groups.clone();
        for (insert, rows) in [(false, input.delta.lost), (true, input.delta.gained)] {
            for (k, v) in rows {
                self.w.visit()?;
                let group = match aggregate {
                    Some((keys, _)) => keys.iter().map(|&s| v[s].clone()).collect(),
                    None => v.clone(),
                };
                touched.insert(group.clone());
                for &s in columns.iter().flatten() {
                    if v[s].is_some() {
                        let id = (group.clone(), s);
                        let n = l.bound.get(&id).copied().unwrap_or(0);
                        if insert {
                            l.bound.put(id, n + 1, self.w);
                        } else if n > 1 {
                            l.bound.put(id, n - 1, self.w);
                        } else {
                            l.bound.take(&id, self.w);
                        }
                    }
                }
                let mut members = l.groups.take(&group, self.w).unwrap_or_default();
                if insert {
                    members.put(k, v, self.w);
                } else {
                    members.take(&k, self.w);
                }
                if members.0.len() != 0 {
                    l.groups.put(group, members, self.w);
                }
            }
        }
        let empty = Rows::default();
        for group in touched {
            self.w.visit()?;
            self.w.stats.affected_groups += 1;
            let previous = old.get(&group).unwrap_or(&empty);
            let before = representative(previous, global)
                .and_then(|k| l.rows.get(&k).map(|v| (k, v.clone())));
            let members = l.groups.get(&group).unwrap_or(&empty);
            let trace = Arc::new(Position::Group(group.clone()));
            l.watches.forget(&trace, self.w);
            let after = if let Some(k) = representative(members, global) {
                let v = match aggregate {
                    None => group,
                    Some((keys, aggs)) => {
                        let counts = columns.as_ref().map(|_| &l.bound);
                        let result = self.aggregate(members, &group, keys, aggs, counts)?;
                        l.watches.remember(&trace, self.ev.store, self.w)?;
                        result
                    }
                };
                Some((k, v))
            } else {
                None
            };
            if before != after {
                if let Some((k, v)) = before {
                    d.record(false, k, v, self.w)?;
                }
                if let Some((k, v)) = after {
                    d.record(true, k, v, self.w)?;
                }
            }
        }
        let slots = match aggregate {
            Some((keys, aggs)) => keys
                .iter()
                .copied()
                .chain(aggs.iter().map(|(s, _)| *s))
                .collect(),
            None => input.slots,
        };
        self.finish(l, d, slots)
    }

    fn aggregate(
        &mut self,
        members: &Rows,
        group: &Values,
        keys: &[Slot],
        aggs: &[(Slot, Agg)],
        counts: Option<&Map<(Values, Slot), usize>>,
    ) -> Try<Values> {
        if let Some(counts) = counts {
            let mut row = vec![None; self.ev.slots];
            for (&s, v) in keys.iter().zip(group.iter()) {
                row[s] = v.clone();
            }
            for (s, agg) in aggs {
                let number = match agg.over {
                    Over::Values(CExpr::Var(v)) => {
                        counts.get(&(group.clone(), v)).copied().unwrap_or(0)
                    }
                    _ => members.0.len(),
                };
                let n = self.ev.integer(number as u64);
                row[*s] = Some(self.ev.store.id_arc(n));
            }
            return Ok(row.into());
        }
        let mut rows = Vec::new();
        for (_, v) in members.0.iter() {
            self.w.visit()?;
            self.w.stats.group_rows += 1;
            rows.push(load(self.ev, v));
        }
        self.w.limit_cursor(self.ev.store);
        let out = self.ev.group(rows, keys, aggs)?;
        Ok(save(self.ev.store, &out[0]))
    }

    /// The rank of an unchanged row moves by at most the number of lost and gained rows.
    /// Apart from the changes themselves, inspect only that many neighbors of each page cut.
    pub(super) fn slice(&mut self, input: Stream, skip: u64, take: Option<u64>) -> Try<Stream> {
        let l = self.layer();
        let mut d = Delta::default();
        let at = |n| usize::try_from(n).unwrap_or(usize::MAX);
        let begin = at(skip);
        let end = at(skip.saturating_add(take.unwrap_or(u64::MAX)));
        let mut keys = BTreeSet::new();
        for (k, _) in input.delta.lost.iter().chain(&input.delta.gained) {
            cancel::poll();
            keys.insert(k.clone());
        }
        let n = keys.len();
        for cut in [begin, end] {
            if cut == 0 || cut >= input.after.0.len().saturating_add(n) {
                continue;
            }
            let start = cut.saturating_sub(n);
            for (k, _) in input.before.0.iter_from(start).take(n.saturating_mul(2)) {
                self.w.visit()?;
                keys.insert(k.clone());
            }
        }
        for k in keys {
            self.w.visit()?;
            let old = l.rows.get(&k);
            let new = input.after.get(&k).filter(|_| {
                let rank = input.after.0.partition_point(&|key| key < &k);
                (begin..end).contains(&rank)
            });
            if old != new {
                if let Some(v) = old {
                    d.record(false, k.clone(), v.clone(), self.w)?;
                }
                if let Some(v) = new {
                    d.record(true, k, v.clone(), self.w)?;
                }
            }
        }
        self.finish(l, d, input.slots)
    }
}
