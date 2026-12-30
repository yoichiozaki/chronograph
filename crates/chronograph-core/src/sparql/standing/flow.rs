//! One pass over the algebra per update. Each operator sees the old and new relations of
//! its inputs and their differences. An entry represents one occurrence, not a distinct row.
//! Its key is the sequence of choices of the ordinary cursor, so order survives deletions,
//! ties, grouping and projections that forget the variables by which the choices differed.

mod group;
mod join;
mod pattern;

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::sync::Arc;

use super::data::{Access, Choice, Edits, Pattern, Read};
use super::{Id, Name, Stop, Try, Work};
use crate::cancel;
use crate::pmap::PMap;
use crate::sparql::algebra::{Op, PTerm, Slot, Step};
use crate::sparql::eval::{Eval, Row};
use crate::sparql::expr::{SortKey, compare_keys};
use crate::sparql::store::{GraphSel, Store};

pub(super) type Values = Arc<[Name]>;
type Key = Arc<Position>;
type Slots = BTreeSet<Slot>;
type Entry = (Key, Values);

#[derive(Eq, PartialEq, Ord, PartialOrd)]
enum Position {
    Row(usize),
    Match(Key, Option<Choice>),
    Pair(Key, Key),
    Branch(usize, Key),
    Graph(Id, Key),
    Ordered(Vec<Sort>, Key),
    Group(Values),
}

struct Sort(Option<SortKey>, bool);

impl Ord for Sort {
    fn cmp(&self, other: &Self) -> Ordering {
        let order = compare_keys(self.0.as_ref(), other.0.as_ref());
        if self.1 { order.reverse() } else { order }
    }
}

impl PartialOrd for Sort {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Sort {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Sort {}

#[derive(Clone)]
struct Map<K, V>(PMap<K, V>);

impl<K: Clone, V: Clone> Default for Map<K, V> {
    fn default() -> Self {
        Self(PMap::new())
    }
}

impl<K: Ord + Clone, V: Clone> Map<K, V> {
    fn get(&self, k: &K) -> Option<&V> {
        self.0.get(k, &Ord::cmp)
    }

    fn put(&mut self, k: K, v: V, w: &mut Work<'_>) -> Option<V> {
        self.0.insert(k, v, &Ord::cmp, &mut w.stats.copied_blocks)
    }

    fn take(&mut self, k: &K, w: &mut Work<'_>) -> Option<V> {
        self.0
            .remove(k, &Ord::cmp, &mut w.stats.copied_blocks)
            .map(|(_, v)| v)
    }
}

impl<K: Ord + Clone, V: Clone> Map<(K, Key), V> {
    fn with<'a>(&'a self, prefix: &'a K) -> impl Iterator<Item = (&'a Key, &'a V)> {
        let at = self.0.partition_point(&|(p, _)| p < prefix);
        self.0
            .iter_from(at)
            .take_while(move |((p, _), _)| p == prefix)
            .map(|((_, k), v)| (k, v))
    }
}

type Rows = Map<Key, Values>;

/// Reads of a solution (for deletion), and solutions of a read (for invalidation).
#[derive(Clone, Default)]
struct Watches {
    reads: Map<Key, Arc<[Read]>>,
    users: Map<(Read, Key), ()>,
}

impl Watches {
    fn dirty(&self, edits: &Edits, w: &mut Work<'_>) -> Try<BTreeSet<Key>> {
        let mut dirty = BTreeSet::new();
        if self.reads.0.len() != 0 {
            for read in &edits.dirty {
                cancel::poll();
                for (k, _) in self.users.with(read) {
                    w.visit()?;
                    dirty.insert(k.clone());
                }
            }
        }
        Ok(dirty)
    }

    fn forget(&mut self, key: &Key, w: &mut Work<'_>) {
        if let Some(reads) = self.reads.take(key, w) {
            for r in reads.iter() {
                cancel::poll();
                self.users.take(&(r.clone(), key.clone()), w);
            }
        }
    }

    fn remember(&mut self, key: &Key, store: &Store, w: &mut Work<'_>) -> Try<()> {
        let reads = access(store).take();
        if !reads.is_empty() {
            for read in &reads {
                cancel::poll();
                self.users.put((read.clone(), key.clone()), (), w);
            }
            self.reads.put(key.clone(), reads.into_iter().collect(), w);
        }
        w.cursor(store)
    }
}

#[derive(Clone, Default)]
struct Layer {
    rows: Rows,
    watches: Watches,
    order: Map<Key, Key>,
    probes: Map<(Pattern, Key), ()>,
    plans: Map<Key, pattern::Route>,
    /// The route that was kept and the one that the ordinary cursor takes, if they differ.
    wanted: Option<(pattern::Route, pattern::Route)>,
    correlated: bool,
    left: Map<(Name, Key), Values>,
    right: Map<(Name, Key), Values>,
    counts: Map<Key, usize>,
    groups: Map<Values, Rows>,
    bound: Map<(Values, Slot), usize>,
    graphs: Map<Id, Arc<State>>,
    graph_step: bool,
}

#[derive(Clone, Default)]
pub(super) struct Delta {
    lost: Vec<Entry>,
    gained: Vec<Entry>,
}

impl Delta {
    pub(super) fn values(&self, insert: bool) -> impl Iterator<Item = &Values> {
        let entries = if insert { &self.gained } else { &self.lost };
        entries.iter().map(|(_, v)| v)
    }

    fn record(&mut self, insert: bool, k: Key, v: Values, w: &mut Work<'_>) -> Try<()> {
        w.visit()?;
        let side = if insert {
            &mut self.gained
        } else {
            &mut self.lost
        };
        if side.len() as u64 >= w.max_solutions {
            return Err(Stop::reason(
                "a complete intermediate relation exceeds max_solutions",
            ));
        }
        w.stats.delta_rows += 1;
        side.push((k, v));
        Ok(())
    }
}

#[derive(Clone)]
struct Stream {
    before: Rows,
    after: Rows,
    delta: Delta,
    slots: Slots,
}

#[derive(Default)]
pub(super) struct State {
    layers: Vec<Layer>,
}

impl State {
    fn rows(&self) -> &Rows {
        &self.layers.last().expect("an operator has a result").rows
    }

    pub(super) fn len(&self) -> usize {
        self.rows().0.len()
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &Values> {
        self.rows().0.iter().map(|(_, v)| v)
    }

    /// The values in the order of the ordinary cursor.
    pub(super) fn in_order(&self) -> Box<dyn Iterator<Item = &Values> + '_> {
        let Some((kept, wanted)) = self.layers.iter().find_map(|l| l.wanted.as_ref()) else {
            return Box::new(self.values());
        };
        let mut rows = Vec::with_capacity(self.len());
        for (k, v) in self.rows().0.iter() {
            cancel::poll();
            rows.push((pattern::place(k, kept, wanted), v));
        }
        rows.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        Box::new(rows.into_iter().map(|(_, v)| v))
    }

    pub(super) fn sharing(&self, other: &Self) -> (usize, usize) {
        self.rows().0.shared_nodes(&other.rows().0)
    }
}

fn access(store: &Store) -> &Access {
    store.standing.as_deref().expect("a standing evaluation")
}

fn load(ev: &mut Eval<'_>, values: &Values) -> Row {
    let mut row = ev.unit();
    for (s, id) in values.iter().enumerate() {
        if let Some(id) = id {
            row[s] = ev.store.intern_id(id);
        }
    }
    row
}

fn save(store: &Store, row: &Row) -> Values {
    row.iter()
        .map(|&t| t.is_bound().then(|| store.id_arc(t)))
        .collect()
}

/// Whether nothing but the order of the result depends on the order of the matches: no page, no
/// group and no other pattern.
fn reorders(op: &Op) -> bool {
    match op {
        Op::Bgp(_) => true,
        Op::Filter(_, a) | Op::Project(a, _) | Op::OrderBy(a, _) => reorders(a),
        Op::Steps(a, steps) => {
            reorders(a) && steps.iter().all(|step| matches!(step, Step::Extend(_)))
        }
        _ => false,
    }
}

/// The relation of the whole query.
pub(super) fn evaluate(
    ev: &mut Eval<'_>,
    op: &Op,
    old: Option<&State>,
    edits: &Edits,
    w: &mut Work<'_>,
) -> Try<(State, Delta)> {
    // Which intermediate relation exceeds a limit depends on the order.
    let reorders = w.max_solutions == u64::MAX && reorders(op);
    run(ev, op, old, edits, reorders, w)
}

fn run(
    ev: &mut Eval<'_>,
    op: &Op,
    old: Option<&State>,
    edits: &Edits,
    reorders: bool,
    w: &mut Work<'_>,
) -> Try<(State, Delta)> {
    let mut machine = Machine {
        ev,
        old,
        edits,
        reorders,
        w,
        next: State::default(),
    };
    let result = machine.apply(op)?;
    Ok((machine.next, result.delta))
}

struct Machine<'a, 'b, 'c> {
    ev: &'a mut Eval<'b>,
    old: Option<&'a State>,
    edits: &'a Edits,
    /// Whether [`State::in_order`] can restore the order of another route.
    reorders: bool,
    w: &'a mut Work<'c>,
    next: State,
}

impl Machine<'_, '_, '_> {
    fn layer(&self) -> Layer {
        self.old
            .map(|s| s.layers[self.next.layers.len()].clone())
            .unwrap_or_default()
    }

    fn finish(&mut self, mut l: Layer, delta: Delta, slots: Slots) -> Try<Stream> {
        let before = l.rows.clone();
        // Every cursor's output is bounded by the corresponding complete relation.
        // A larger relation can be legal after an early stop: let the cursor decide then.
        let next_size = before.0.len().saturating_sub(delta.lost.len()) + delta.gained.len();
        self.ev.check_size(next_size as u64)?;
        // Two groups can exchange their first solution, so all removals precede insertions.
        if delta.lost.len() == before.0.len() {
            l.rows = Rows::default();
        } else {
            for (k, _) in &delta.lost {
                cancel::poll();
                if l.rows.take(k, self.w).is_none() {
                    return Err(Stop::reason("a missing occurrence during maintenance"));
                }
            }
        }
        for (k, v) in &delta.gained {
            cancel::poll();
            if l.rows.put(k.clone(), v.clone(), self.w).is_some() {
                return Err(Stop::reason("a duplicate occurrence during maintenance"));
            }
        }
        let after = l.rows.clone();
        self.next.layers.push(l);
        Ok(Stream {
            before,
            after,
            delta,
            slots,
        })
    }

    fn apply(&mut self, op: &Op) -> Try<Stream> {
        match op {
            Op::Unit => self.table(&[], &[vec![]]),
            Op::Table(slots, rows) => self.table(slots, rows),
            Op::Bgp(atoms) => {
                let unit = self.apply(&Op::Unit)?;
                self.pattern(unit, atoms, false)
            }
            Op::Steps(first, steps) => {
                let mut input = self.apply(first)?;
                for step in steps {
                    input = self.step(input, step)?;
                }
                Ok(input)
            }
            Op::Union(branches) => self.union(branches),
            Op::Graph(name, inner) => self.graph(*name, inner),
            Op::Filter(filters, a) => {
                let input = self.apply(a)?;
                self.map(input, false, |ev, k, v| {
                    let mut row = load(ev, v);
                    Ok(ev
                        .passes(filters, &mut row)?
                        .then(|| (k.clone(), v.clone())))
                })
            }
            Op::OrderBy(a, conditions) => {
                let input = self.apply(a)?;
                self.map(input, true, |ev, k, v| {
                    let mut row = load(ev, v);
                    let mut order = Vec::with_capacity(conditions.len());
                    for (expr, desc) in conditions {
                        let t = ev.value_tid(expr, &mut row)?;
                        order.push(Sort(t.map(|t| ev.sort_key(t)), *desc));
                    }
                    Ok(Some((
                        Arc::new(Position::Ordered(order, k.clone())),
                        v.clone(),
                    )))
                })
            }
            Op::Project(a, map) => {
                let mut input = self.apply(a)?;
                input.slots = map.iter().map(|&(_, b)| b).collect();
                self.map(input, false, |ev, k, v| {
                    let mut row = vec![None; ev.slots];
                    for &(a, b) in map {
                        row[b] = v[a].clone();
                    }
                    Ok(Some((k.clone(), row.into())))
                })
            }
            Op::Group { input, keys, aggs } => {
                let input = self.apply(input)?;
                self.group(input, Some((keys, aggs)))
            }
            Op::Distinct(a) => {
                let input = self.apply(a)?;
                self.group(input, None)
            }
            Op::Slice(a, skip, take) => {
                let input = self.apply(a)?;
                self.slice(input, *skip, *take)
            }
        }
    }

    fn table(&mut self, slots: &[Slot], rows: &[Vec<crate::sparql::store::Tid>]) -> Try<Stream> {
        let mut d = Delta::default();
        if self.old.is_none() {
            for (i, values) in rows.iter().enumerate() {
                let mut row = self.ev.unit();
                for (&s, &v) in slots.iter().zip(values) {
                    row[s] = v;
                }
                d.record(
                    true,
                    Arc::new(Position::Row(i)),
                    save(self.ev.store, &row),
                    self.w,
                )?;
            }
        }
        self.finish(self.layer(), d, slots.iter().copied().collect())
    }

    fn map(
        &mut self,
        input: Stream,
        ordered: bool,
        mut f: impl FnMut(&mut Eval<'_>, &Key, &Values) -> Try<Option<Entry>>,
    ) -> Try<Stream> {
        let mut l = self.layer();
        let mut d = Delta::default();
        if input.after.0.len() == 0 && input.before.0.len() != 0 {
            for (k, v) in l.rows.0.iter() {
                d.record(false, k.clone(), v.clone(), self.w)?;
            }
            l.order = Map::default();
            l.watches = Watches::default();
            return self.finish(l, d, input.slots);
        }
        let mut dirty = l.watches.dirty(self.edits, self.w)?;
        for (k, _) in &input.delta.lost {
            dirty.remove(k);
        }
        for k in input.delta.lost.iter().map(|e| &e.0).chain(&dirty) {
            cancel::poll();
            l.watches.forget(k, self.w);
            let out = if ordered {
                l.order.take(k, self.w).expect("an order key")
            } else {
                k.clone()
            };
            if let Some(v) = l.rows.get(&out) {
                d.record(false, out, v.clone(), self.w)?;
            }
        }
        let again = dirty
            .iter()
            .map(|k| (k, input.after.get(k).expect("a surviving input")));
        for (k, v) in input.delta.gained.iter().map(|(k, v)| (k, v)).chain(again) {
            self.w.visit()?;
            self.w.limit_cursor(self.ev.store);
            let output = f(self.ev, k, v)?;
            l.watches.remember(k, self.ev.store, self.w)?;
            if let Some((out, values)) = output {
                if ordered {
                    l.order.put(k.clone(), out.clone(), self.w);
                }
                d.record(true, out, values, self.w)?;
            }
        }
        self.finish(l, d, input.slots)
    }

    fn union(&mut self, branches: &[Op]) -> Try<Stream> {
        let mut d = Delta::default();
        let mut slots = Slots::new();
        for (i, op) in branches.iter().enumerate() {
            let b = self.apply(op)?;
            slots.extend(b.slots);
            for (insert, rows) in [(false, b.delta.lost), (true, b.delta.gained)] {
                for (k, v) in rows {
                    d.record(insert, Arc::new(Position::Branch(i, k)), v, self.w)?;
                }
            }
        }
        self.finish(self.layer(), d, slots)
    }

    fn graph(&mut self, name: PTerm, op: &Op) -> Try<Stream> {
        let mut l = self.layer();
        l.graph_step = true;
        let mut d = Delta::default();
        let data = &access(self.ev.store).data;
        // A nested GRAPH or a planner estimate can read outside this named graph.
        let revisit = l.correlated && !self.edits.dirty.is_empty();
        let affected = match name {
            PTerm::Const(t) => {
                let name = self.ev.store.id_arc(t);
                let needed = self.old.is_none() || revisit || self.edits.graphs.contains(&name);
                BTreeSet::from_iter(needed.then_some(name))
            }
            PTerm::Var(_) if self.old.is_none() => data.graphs().cloned().collect(),
            PTerm::Var(_) => {
                let mut names = self.edits.graphs.clone();
                if revisit {
                    names.extend(l.graphs.0.iter().map(|(name, _)| name.clone()));
                }
                names
            }
        };
        for g in affected {
            self.w.visit()?;
            let old = l.graphs.get(&g);
            let mut change = Delta::default();
            if access(self.ev.store).data.contains(&g) {
                let outer = std::mem::replace(&mut self.ev.graph, GraphSel::Named(g.clone()));
                let (next, delta) =
                    run(self.ev, op, old.map(Arc::as_ref), self.edits, false, self.w)?;
                self.ev.graph = outer;
                // Even an empty nested GRAPH can start producing rows when a previously
                // absent graph first appears.
                l.correlated |= next
                    .layers
                    .iter()
                    .any(|child| child.watches.reads.0.len() != 0 || child.graph_step);
                change = delta;
                l.graphs.put(g.clone(), next.into(), self.w);
            } else if let Some(old) = l.graphs.take(&g, self.w) {
                for (k, v) in old.rows().0.iter() {
                    change.record(false, k.clone(), v.clone(), self.w)?;
                }
            }
            for (insert, rows) in [(false, change.lost), (true, change.gained)] {
                for (k, mut v) in rows {
                    if let PTerm::Var(s) = name {
                        if v[s].as_ref().is_some_and(|value| *value != g) {
                            continue;
                        }
                        Arc::make_mut(&mut v)[s] = Some(g.clone());
                    }
                    d.record(insert, Arc::new(Position::Graph(g.clone(), k)), v, self.w)?;
                }
            }
        }
        // The schema cannot depend on whether a GRAPH has a solution in this version.
        let slots = written(op)
            .into_iter()
            .chain(match name {
                PTerm::Var(s) => Some(s),
                PTerm::Const(_) => None,
            })
            .collect();
        self.finish(l, d, slots)
    }
}

fn written(op: &Op) -> Slots {
    match op {
        Op::Unit => Slots::new(),
        Op::Bgp(atoms) => atoms
            .iter()
            .flat_map(|a| a.terms())
            .filter_map(|t| if let PTerm::Var(s) = t { Some(s) } else { None })
            .collect(),
        Op::Table(slots, _) => slots.iter().copied().collect(),
        Op::OrderBy(a, _) | Op::Filter(_, a) | Op::Distinct(a) | Op::Slice(a, ..) => written(a),
        Op::Union(branches) => branches.iter().flat_map(written).collect(),
        Op::Steps(first, steps) => {
            let mut slots = written(first);
            for step in steps {
                match step {
                    Step::Join(a) | Step::LeftJoin(a, _) => slots.extend(written(a)),
                    Step::Minus(_) => {}
                    Step::Service(_) => unreachable!("a standing query calls no service"),
                    Step::Extend(items) => slots.extend(items.iter().map(|(s, _)| *s)),
                }
            }
            slots
        }
        Op::Graph(name, a) => {
            let mut slots = written(a);
            if let PTerm::Var(s) = name {
                slots.insert(*s);
            }
            slots
        }
        Op::Project(_, columns) => columns.iter().map(|&(_, s)| s).collect(),
        Op::Group { keys, aggs, .. } => keys
            .iter()
            .copied()
            .chain(aggs.iter().map(|(s, _)| *s))
            .collect(),
    }
}
