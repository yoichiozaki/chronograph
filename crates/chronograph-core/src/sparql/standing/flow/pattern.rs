//! A basic graph pattern is a sequence of prefix relations. A new prefix reads the new data;
//! a lost one takes all its extensions with it. Only prefixes common to both versions look at
//! individual changed triples. Thus a derivation involving several changes is processed once.

use super::*;
use crate::sparql::algebra::{Atom, TriplePat};
use crate::sparql::eval::Bound;
use crate::sparql::standing::data::Hit;
use crate::sparql::standing::reads::name;

/// Atom number, and whether the cursor visits predicates before endpoints.
pub(super) type Route = Arc<[(usize, bool)]>;

fn route(ev: &mut Eval<'_>, atoms: &[Atom], input: &Values, correlated: bool) -> Route {
    let order = walk(ev, atoms, input, correlated, |ev, _, left, bound, row| {
        Some(ev.next_atom(atoms, left, bound, row))
    });
    order.expect("every step has a next atom")
}

/// Whether no step of `kept` expects more than twice the matches of the best atom at its place.
fn good_enough(
    ev: &mut Eval<'_>,
    atoms: &[Atom],
    input: &Values,
    correlated: bool,
    kept: &Route,
) -> bool {
    walk(ev, atoms, input, correlated, |ev, i, left, bound, row| {
        let at = left.iter().position(|&atom| atom == kept[i].0)?;
        ev.nearly_next(atoms, left, at, bound, row).then_some(at)
    })
    .is_some()
}

/// Takes the atoms in the order in which `next` picks one of those that are left, unless it gives up.
fn walk(
    ev: &mut Eval<'_>,
    atoms: &[Atom],
    input: &Values,
    correlated: bool,
    mut next: impl FnMut(&mut Eval<'_>, usize, &[usize], &[Bound], &Row) -> Option<usize>,
) -> Option<Route> {
    let row = if correlated {
        load(ev, input)
    } else {
        ev.unit()
    };
    let mut bound: Vec<_> = row
        .iter()
        .map(|t| {
            if t.is_bound() {
                Bound::Before
            } else {
                Bound::No
            }
        })
        .collect();
    let mut left: Vec<_> = (0..atoms.len()).collect();
    let mut order = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let at = next(ev, order.len(), &left, &bound, &row)?;
        let index = left.remove(at);
        let free = |t| matches!(t, PTerm::Var(s) if bound[s] == Bound::No);
        let by_predicate = matches!(&atoms[index], Atom::Triple(t) if free(t.s) && free(t.o));
        order.push((index, by_predicate));
        for term in atoms[index].terms() {
            if let PTerm::Var(s) = term
                && bound[s] == Bound::No
            {
                bound[s] = Bound::Here;
            }
        }
    }
    Some(order.into())
}

/// Places a match as if its pattern had been matched in the order of `wanted` instead of `kept`:
/// both orders choose the same triples, and a cursor's place is the sequence of its choices.
pub(super) fn place<'a>(
    mut k: &'a Key,
    kept: &Route,
    wanted: &Route,
) -> (Vec<&'a [Sort]>, Vec<Option<Choice>>) {
    let mut sorted = Vec::new();
    while let Position::Ordered(by, inner) = &**k {
        sorted.push(&by[..]);
        k = inner;
    }
    let mut chosen = vec![None; kept.len()];
    for &(atom, by_predicate) in kept.iter().rev() {
        let Position::Match(before, choice) = &**k else {
            unreachable!("a match has a choice for each atom");
        };
        chosen[atom] = choice.as_ref().map(|choice| (choice, by_predicate));
        k = before;
    }
    let choices = wanted.iter().map(|&(atom, by_predicate)| {
        chosen[atom].map(|(choice, was)| match choice {
            Choice::Edge(t) if was != by_predicate => {
                let [a, b, c] = &**t;
                Choice::Edge(Arc::new(if was {
                    [b.clone(), c.clone(), a.clone()]
                } else {
                    [c.clone(), a.clone(), b.clone()]
                }))
            }
            choice => choice.clone(),
        })
    });
    (sorted, choices.collect())
}

pub(super) fn parent(k: &Key) -> &Key {
    match &**k {
        Position::Match(parent, _) | Position::Pair(parent, _) => parent,
        _ => unreachable!("a match extends a prefix"),
    }
}

pub(super) fn root(mut k: &Key, levels: usize) -> &Key {
    for _ in 0..levels {
        k = parent(k);
    }
    k
}

fn lookup(store: &Store, graph: &Name, t: &TriplePat, v: &Values) -> Pattern {
    let terms = [t.s, t.p, t.o].map(|t| match t {
        PTerm::Var(s) => v[s].clone(),
        PTerm::Const(t) => Some(store.id_arc(t)),
    });
    (graph.clone(), terms)
}

fn bind(atom: &Atom, input: &Values, values: &[Id]) -> Option<Values> {
    let mut row = input.to_vec();
    for (term, value) in atom.terms().zip(values) {
        if let PTerm::Var(s) = term {
            if row[s].as_ref().is_some_and(|old| old != value) {
                return None;
            }
            row[s] = Some(value.clone());
        }
    }
    Some(row.into())
}

struct Level<'a> {
    i: usize,
    atoms: &'a [Atom],
    plans: &'a Map<Key, Route>,
}

impl Level<'_> {
    fn atom(&self, key: &Key) -> (&Atom, bool) {
        let plan = self
            .plans
            .get(root(key, self.i))
            .expect("a route for the pattern");
        let (index, by_predicate) = plan[self.i];
        (&self.atoms[index], by_predicate)
    }

    fn extend(
        &self,
        prefix: (&Key, &Values),
        hit: &Hit,
        insert: bool,
        d: &mut Delta,
        w: &mut Work<'_>,
    ) -> Try<()> {
        w.visit()?;
        w.stats.scanned_triples += 1;
        let (k, v) = prefix;
        let (atom, by_predicate) = self.atom(k);
        if let Some(next) = bind(atom, v, &*hit.triple) {
            // In a non-correlated join a later left solution may bind a position the first
            // did not. Narrowing its scan must not change the right side's enumeration order.
            let choice = match &hit.choice {
                Choice::Edge(_)
                    if by_predicate
                        && (hit.pattern.1[0].is_some() || hit.pattern.1[2].is_some()) =>
                {
                    let [s, p, o] = &*hit.triple;
                    Choice::Edge(Arc::new([p.clone(), s.clone(), o.clone()]))
                }
                other => other.clone(),
            };
            d.record(
                insert,
                Arc::new(Position::Match(k.clone(), Some(choice))),
                next,
                w,
            )?;
        }
        Ok(())
    }
}

impl Machine<'_, '_, '_> {
    /// The cursor's plan depends on predicate counts and on the degrees of constants and
    /// values supplied from outside the pattern. A different choice changes the order even
    /// if no match is lost. Reopen just the inputs whose route actually changed. If the order
    /// matters to nothing but the final reading, a route that is still good enough stays, and
    /// the reading puts the matches into the order of the new one.
    fn plan(
        &mut self,
        input: &mut Stream,
        atoms: &[Atom],
        correlated: bool,
    ) -> Try<(Map<Key, Route>, Map<Key, Route>)> {
        let mut l = self.layer();
        let before = l.plans.clone();
        let mut dirty = l.watches.dirty(self.edits, self.w)?;
        if l.correlated != correlated {
            for (k, _) in input.before.0.iter() {
                self.w.visit()?;
                dirty.insert(k.clone());
            }
        }
        l.correlated = correlated;
        for (key, _) in &input.delta.lost {
            cancel::poll();
            dirty.remove(key);
            l.watches.forget(key, self.w);
            l.plans.take(key, self.w);
        }
        for (key, v) in &input.delta.gained {
            cancel::poll();
            let r = route(self.ev, atoms, v, correlated);
            l.wanted = None;
            l.watches.remember(key, self.ev.store, self.w)?;
            l.plans.put(key.clone(), r, self.w);
        }
        for key in dirty {
            let v = input.after.get(&key).expect("a surviving input");
            l.watches.forget(&key, self.w);
            let best = route(self.ev, atoms, v, correlated);
            let r = match l.plans.get(&key) {
                Some(kept) if self.reorders && good_enough(self.ev, atoms, v, correlated, kept) => {
                    kept.clone()
                }
                _ => best.clone(),
            };
            l.wanted = (r != best).then(|| (r.clone(), best));
            l.watches.remember(&key, self.ev.store, self.w)?;
            if Some(&r) != l.plans.get(&key) {
                self.w.stats.replanned += 1;
                l.plans.put(key.clone(), r, self.w);
                input.delta.lost.push((key.clone(), v.clone()));
                input.delta.gained.push((key, v.clone()));
            }
        }
        let after = l.plans.clone();
        self.next.layers.push(l);
        Ok((before, after))
    }

    pub(super) fn pattern(
        &mut self,
        mut input: Stream,
        atoms: &[Atom],
        correlated: bool,
    ) -> Try<Stream> {
        if atoms.is_empty() {
            return Ok(input);
        }
        for term in atoms.iter().flat_map(Atom::terms) {
            if let PTerm::Var(s) = term {
                input.slots.insert(s);
            }
        }
        let (old, new) = self.plan(&mut input, atoms, correlated)?;
        let graph = name(&self.ev.graph);
        for i in 0..atoms.len() {
            let before = Level {
                i,
                atoms,
                plans: &old,
            };
            let after = Level {
                i,
                atoms,
                plans: &new,
            };
            let mut l = self.layer();
            let mut d = Delta::default();
            for (k, v) in &input.delta.lost {
                self.w.visit()?;
                if let (Atom::Triple(t), _) = before.atom(k) {
                    let pattern = lookup(self.ev.store, &graph, t, v);
                    l.probes.take(&(pattern, k.clone()), self.w);
                }
                let start = l.rows.0.partition_point(&|key| parent(key) < k);
                for (child, row) in l
                    .rows
                    .0
                    .iter_from(start)
                    .take_while(|(key, _)| parent(key) == k)
                {
                    d.record(false, child.clone(), row.clone(), self.w)?;
                }
            }
            for (hit, &insert) in self.edits.hits.get(&graph).into_iter().flatten() {
                cancel::poll();
                for (k, _) in l.probes.with(&hit.pattern) {
                    let v = input.after.get(k).expect("the unchanged prefix");
                    after.extend((k, v), hit, insert, &mut d, self.w)?;
                }
            }
            for (k, v) in &input.delta.gained {
                self.w.visit()?;
                let (atom, _) = after.atom(k);
                match atom {
                    Atom::Triple(t) => {
                        let pattern = lookup(self.ev.store, &graph, t, v);
                        let data = &access(self.ev.store).data;
                        for hit in data.matching(&pattern) {
                            after.extend((k, v), hit, true, &mut d, self.w)?;
                        }
                        l.probes.put((pattern, k.clone()), (), self.w);
                    }
                    Atom::Term(slot, parts, _) => {
                        let ev = &mut self.ev;
                        let row = load(ev, v);
                        if !row[*slot].is_bound()
                            && parts.iter().any(|&t| ev.resolve(&row, t).is_none())
                        {
                            return Err(Stop::reason("a triple term with no bound side"));
                        }
                        if let Some(parts) = ev.triple_term(atom, &row)?
                            && let Some(out) = bind(atom, v, &parts.map(|t| ev.store.id_arc(t)))
                        {
                            d.record(
                                true,
                                Arc::new(Position::Match(k.clone(), None)),
                                out,
                                self.w,
                            )?;
                        }
                    }
                    Atom::Path(..) => unreachable!("checked by Reads"),
                }
            }
            input = self.finish(l, d, input.slots)?;
        }
        Ok(input)
    }
}
