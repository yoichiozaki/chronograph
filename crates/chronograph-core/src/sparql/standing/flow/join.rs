//! General joins are bilinear. Delete left rows, move the right side against the surviving
//! left rows, then add left rows. A left join counts the pairs that pass its condition; MINUS
//! counts the compatible pairs that actually share a binding.

use super::*;

impl Machine<'_, '_, '_> {
    pub(super) fn step(&mut self, mut left: Stream, step: &Step) -> Try<Stream> {
        let (op, condition, minus) = match step {
            Step::Extend(items) => {
                left.slots.extend(items.iter().map(|(s, _)| *s));
                return self.map(left, false, |ev, k, v| {
                    let row = load(ev, v);
                    Ok(ev
                        .extend(row, items)?
                        .map(|out| (k.clone(), save(ev.store, &out))))
                });
            }
            Step::Join(Op::Bgp(atoms)) => {
                let correlated = left.after.0.first().is_some_and(|(_, row)| {
                    atoms
                        .iter()
                        .flat_map(|a| a.terms())
                        .any(|t| matches!(t, PTerm::Var(s) if row[s].is_some()))
                });
                return self.pattern(left, atoms, correlated);
            }
            Step::Join(op) => {
                let right = self.apply(op)?;
                return self.join(&left, right, false);
            }
            Step::Minus(op) => (op, None, true),
            Step::Service(_) => unreachable!("a standing query calls no service"),
            Step::LeftJoin(op, condition) => (op, condition.as_ref(), false),
        };
        let (mut matched, pattern_steps) = match op {
            Op::Bgp(atoms) if !minus => {
                (self.pattern(left.clone(), atoms, true)?, Some(atoms.len()))
            }
            _ => {
                let right = self.apply(op)?;
                (self.join(&left, right, minus)?, None)
            }
        };
        if let Some(expr) = condition {
            matched = self.map(matched, false, |ev, k, v| {
                let mut row = load(ev, v);
                Ok(ev.ebv_of(expr, &mut row)?.then(|| (k.clone(), v.clone())))
            })?;
        }
        self.gate(left, matched, pattern_steps, minus)
    }

    fn join(&mut self, left: &Stream, right: Stream, minus: bool) -> Try<Stream> {
        let mut l = self.layer();
        let mut d = Delta::default();
        let common = left.slots.intersection(&right.slots).next().copied();
        let value = |v: &Values| common.and_then(|s| v[s].clone());
        let mut slots = left.slots.clone();
        slots.extend(right.slots);
        if minus && common.is_none() {
            return self.finish(l, d, slots);
        }
        for (k, v) in &left.delta.lost {
            let val = value(v);
            probe(&l.right, &val, |x, y| {
                pair((k, v), (x, y), minus, false, &mut d, self.w)
            })?;
            l.left.take(&(val, k.clone()), self.w);
        }
        for (insert, rows) in [(false, right.delta.lost), (true, right.delta.gained)] {
            for (k, v) in rows {
                let val = value(&v);
                probe(&l.left, &val, |x, y| {
                    pair((x, y), (&k, &v), minus, insert, &mut d, self.w)
                })?;
                if insert {
                    l.right.put((val, k), v, self.w);
                } else {
                    l.right.take(&(val, k), self.w);
                }
            }
        }
        for (k, v) in &left.delta.gained {
            let val = value(v);
            probe(&l.right, &val, |x, y| {
                pair((k, v), (x, y), minus, true, &mut d, self.w)
            })?;
            l.left.put((val, k.clone()), v.clone(), self.w);
        }
        self.finish(l, d, slots)
    }

    fn gate(
        &mut self,
        left: Stream,
        pairs: Stream,
        pattern_steps: Option<usize>,
        minus: bool,
    ) -> Try<Stream> {
        let mut l = self.layer();
        let mut d = Delta::default();
        let mut affected = BTreeSet::new();
        let before = l.counts.clone();
        for (k, _) in left.delta.lost.iter().chain(&left.delta.gained) {
            cancel::poll();
            affected.insert(k.clone());
        }
        for (insert, rows) in [(false, pairs.delta.lost), (true, pairs.delta.gained)] {
            for (k, v) in rows {
                self.w.visit()?;
                let first = pattern::root(&k, pattern_steps.unwrap_or(1)).clone();
                affected.insert(first.clone());
                let n = l.counts.get(&first).copied().unwrap_or(0);
                if insert {
                    l.counts.put(first.clone(), n + 1, self.w);
                } else if n > 1 {
                    l.counts.put(first.clone(), n - 1, self.w);
                } else {
                    l.counts.take(&first, self.w);
                }
                if !minus {
                    // The pair already contains the left key. Putting it there twice makes
                    // comparing equal keys exponential in a chain of OPTIONALs.
                    d.record(insert, k, v, self.w)?;
                }
            }
        }
        for k in affected {
            self.w.visit()?;
            let old = left.before.get(&k).filter(|_| before.get(&k).is_none());
            let new = left.after.get(&k).filter(|_| l.counts.get(&k).is_none());
            if old != new {
                let place = match pattern_steps {
                    Some(steps) => {
                        (0..steps).fold(k, |key, _| Arc::new(Position::Match(key, None)))
                    }
                    None => Arc::new(Position::Pair(k, Arc::new(Position::Row(0)))),
                };
                if let Some(v) = old {
                    d.record(false, place.clone(), v.clone(), self.w)?;
                }
                if let Some(v) = new {
                    d.record(true, place, v.clone(), self.w)?;
                }
            }
        }
        self.finish(l, d, if minus { left.slots } else { pairs.slots })
    }
}

fn probe(
    index: &Map<(Name, Key), Values>,
    value: &Name,
    mut f: impl FnMut(&Key, &Values) -> Try<()>,
) -> Try<()> {
    cancel::poll();
    if value.is_some() {
        // UNDEF on either side is compatible with every value.
        for (k, v) in index.with(value).chain(index.with(&None)) {
            f(k, v)?;
        }
    } else {
        for ((_, k), v) in index.0.iter() {
            f(k, v)?;
        }
    }
    Ok(())
}

fn pair(
    (a, x): (&Key, &Values),
    (b, y): (&Key, &Values),
    minus: bool,
    insert: bool,
    out: &mut Delta,
    w: &mut Work<'_>,
) -> Try<()> {
    w.visit()?;
    w.stats.compared_rows += 1;
    let mut shared = false;
    for (left, right) in x.iter().zip(y.iter()) {
        if left.is_some() && right.is_some() {
            if left != right {
                return Ok(());
            }
            shared = true;
        }
    }
    if !minus || shared {
        let v = if minus {
            x.clone()
        } else {
            x.iter()
                .zip(y.iter())
                .map(|(x, y)| x.as_ref().or(y.as_ref()).cloned())
                .collect()
        };
        out.record(insert, Arc::new(Position::Pair(a.clone(), b.clone())), v, w)?;
    }
    Ok(())
}
