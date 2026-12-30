//! The lists that `IN` looks into.
//!
//! `x IN list` compares `x` with one item after the other. That is its definition ([`contains`]), but
//! a statement that asks it for every row takes the product of the rows and the items. So a list is
//! put into a set ([`ListSet`]), which gives the same answers, null among them, without going through
//! the items:
//!
//! * once for the run of a statement if it is the same for every row, as a parameter is ([`Lists`]);
//! * once for all rows that share it if it comes from an earlier clause ([`Recent`]).

use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

use super::links::Part;
use super::syntax::Nth;
use super::value::{Shared, V, cmp_lists, equal, float_to_int};
use crate::attrs::Value;
use crate::cancel::{Ticker, poll_by};

/// A list. A copy of it takes no time.
#[derive(Clone, Debug)]
pub(crate) enum List {
    Items(Shared<Vec<V>>),
    /// The relationships of a trail, which a match has in common with others. Whoever reads them all
    /// writes them out for that ([`List::items`]), and does not keep them with the value: the
    /// matches of a chain would take the square of its length again.
    Trail(Part),
}

impl List {
    pub(crate) fn len(&self) -> usize {
        match self {
            List::Items(items) => items.len(),
            List::Trail(part) => part.len() as usize,
        }
    }

    /// Item number `i`, without the others.
    pub(crate) fn get(&self, i: usize) -> Option<V> {
        match self {
            List::Items(items) => items.get(i).cloned(),
            List::Trail(part) => part.get(i).map(|(a, b)| V::Edge(a, b)),
        }
    }

    /// The items from number `from` on and before `to`, which is not above the length.
    pub(crate) fn slice(&self, from: usize, to: usize) -> List {
        match self {
            List::Items(items) => items.get(from..to).unwrap_or(&[]).to_vec().into(),
            List::Trail(part) if from < to => List::Trail(part.slice(from as u32, to as u32)),
            List::Trail(_) => Vec::new().into(),
        }
    }

    pub(crate) fn items(&self) -> Cow<'_, [V]> {
        match self {
            List::Items(items) => Cow::Borrowed(items),
            List::Trail(part) => Cow::Owned(written(part)),
        }
    }

    /// The list with its items written out.
    pub(crate) fn into_items(self) -> Shared<Vec<V>> {
        match self {
            List::Items(items) => items,
            List::Trail(part) => written(&part).into(),
        }
    }

    /// The items to change (see [`Shared::make_mut`]).
    pub(crate) fn make_mut(&mut self) -> &mut Vec<V> {
        if let List::Trail(part) = self {
            *self = written(part).into();
        }
        match self {
            List::Items(items) => items.make_mut(),
            List::Trail(_) => unreachable!("the items are written out"),
        }
    }

    /// Whether both are the same one, and not only equal.
    pub(crate) fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (List::Items(x), List::Items(y)) => x.is(y),
            (List::Trail(x), List::Trail(y)) => x.is(y),
            _ => false,
        }
    }

    /// See [`V::shared_at`].
    pub(crate) fn shared_at(&self) -> Option<(usize, u32)> {
        match self {
            List::Items(items) => items.shared_at().map(|at| (at, 0)),
            List::Trail(part) => part.shared_at(),
        }
    }

    /// The order of the first items that differ in the order `compare`, or else the shorter list first.
    pub(crate) fn cmp_by(&self, other: &Self, compare: impl Fn(&V, &V) -> Ordering) -> Ordering {
        match (self, other) {
            (List::Trail(x), List::Trail(y)) => {
                x.cmp_by(y, |a, b| compare(&V::Edge(a.0, a.1), &V::Edge(b.0, b.1)))
            }
            _ => cmp_lists(&self.items(), &other.items(), compare),
        }
    }
}

fn written(part: &Part) -> Vec<V> {
    #[cfg(test)]
    super::matcher::probes::count_materialized(part.len() as usize);
    let mut items: Vec<V> = part
        .back()
        .map(|link| V::Edge(link.edge.0, link.edge.1))
        .collect();
    items.reverse();
    items
}

impl From<Vec<V>> for List {
    fn from(items: Vec<V>) -> Self {
        List::Items(items.into())
    }
}

impl FromIterator<V> for List {
    fn from_iter<I: IntoIterator<Item = V>>(items: I) -> Self {
        List::Items(items.into_iter().collect())
    }
}

/// `x IN items`: whether `x` equals an item, or null (`None`) if none does but a comparison is null.
pub(crate) fn contains(x: &V, items: &[V]) -> Option<bool> {
    #[cfg(test)]
    probes::count(items.len());
    let mut unknown = false;
    for item in items {
        match equal(x, item) {
            Some(true) => return Some(true),
            None => unknown = true,
            Some(false) => {}
        }
    }
    (!unknown).then_some(false)
}

/// An item of a set. Its equality is `=`, an equivalence among the values that equal themselves.
struct Item(V);

impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        equal(&self.0, &other.0) == Some(true)
    }
}

impl Eq for Item {}

impl Hash for Item {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash(&self.0, state);
    }
}

/// Hashes values that are equal alike: a float with the value of an integer like that integer.
fn hash<H: Hasher>(v: &V, state: &mut H) {
    match v {
        V::Null => state.write_u8(0),
        V::Bool(b) => state.write_u8(1 + u8::from(*b)),
        V::Int(i) => {
            state.write_u8(3);
            state.write_i64(*i);
        }
        V::Float(x) => match float_to_int(*x).filter(|i| *i as f64 == *x) {
            Some(i) => hash(&V::Int(i), state),
            None => {
                state.write_u8(4);
                state.write_u64(x.to_bits());
            }
        },
        V::Str(s) => {
            state.write_u8(5);
            s.hash(state);
        }
        V::List(items) => {
            state.write_u8(6);
            state.write_usize(items.len());
            items.items().iter().for_each(|x| hash(x, state));
        }
        V::Map(map) => {
            state.write_u8(7);
            state.write_usize(map.len());
            for (key, x) in map {
                key.hash(state);
                hash(x, state);
            }
        }
        V::Node(n) => {
            state.write_u8(8);
            state.write_u32(*n);
        }
        V::Edge(a, b) => {
            state.write_u8(9);
            state.write_u32(*a);
            state.write_u32(*b);
        }
        V::Path(path) => {
            state.write_u8(10);
            path.hash(state);
        }
    }
}

/// A list as a set of its items.
pub(crate) struct ListSet {
    /// The items that equal themselves, each once.
    items: HashSet<Item>,
    /// The lists and maps that do not, for a null or NaN in them: nothing equals them, but it may be
    /// unknown whether another list or map does.
    open: Vec<V>,
    /// Whether null is an item.
    null: bool,
    /// Whether there is no item at all.
    empty: bool,
}

impl ListSet {
    pub(crate) fn new(list: &[V]) -> Self {
        let ticker = Ticker::new();
        let mut set = ListSet {
            items: HashSet::with_capacity(list.len()),
            open: Vec::new(),
            null: false,
            empty: list.is_empty(),
        };
        #[cfg(test)]
        probes::count(list.len());
        for x in list {
            ticker.tick();
            if equal(x, x) == Some(true) {
                set.items.insert(Item(x.clone()));
            } else if matches!(x, V::List(_) | V::Map(_)) {
                set.open.push(x.clone());
            } else {
                // Null, or NaN, which equals nothing, and that is known.
                set.null |= matches!(x, V::Null);
            }
        }
        set
    }

    /// What [`contains`] gives for the list.
    pub(crate) fn contains(&self, x: &V) -> Option<bool> {
        if matches!(x, V::Null) {
            return self.empty.then_some(false);
        }
        // (A copy of a value takes no time: lists and maps are shared.)
        if self.items.contains(&Item(x.clone())) {
            return Some(true);
        }
        let unknown = self.null || matches!(x, V::List(_) | V::Map(_)) && self.undecided(x);
        (!unknown).then_some(false)
    }

    /// Whether comparing the list or map `x` with an item gives null. That takes a null in one of
    /// them, so an `x` without any is compared with few items or none.
    fn undecided(&self, x: &V) -> bool {
        let ticker = Ticker::new();
        let items = (equal(x, x) != Some(true)).then(|| self.items());
        let mut items = items.into_iter().flatten().chain(&self.open);
        items.any(|item| {
            ticker.tick();
            #[cfg(test)]
            probes::count(1);
            equal(x, item).is_none()
        })
    }

    /// The items that something can equal, each once, in any order.
    pub(crate) fn items(&self) -> impl Iterator<Item = &V> {
        self.items.iter().map(|item| &item.0)
    }

    /// The number of [`ListSet::items`].
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }
}

/// The right side of an `IN`.
pub(crate) enum Side {
    /// It may be another one for the next row.
    Varies,
    /// The same list for every row.
    Set(ListSet),
    /// The same value for every row, which is no list.
    Value(V),
}

/// The lists that are the same for every row of a statement that runs with certain parameters. They
/// hold no node, so they are the same on every version, too.
pub(crate) struct Lists {
    /// The right sides of the `IN`s, by their numbers.
    sides: Vec<OnceLock<Side>>,
    /// The parameters that are lists or maps, so that rows do not get one each.
    params: BTreeMap<String, OnceLock<V>>,
}

impl Lists {
    /// `n`: how many `IN`s the statement has.
    pub(crate) fn new(n: usize, params: &BTreeMap<String, Value>) -> Self {
        let long = params
            .iter()
            .filter(|(_, v)| matches!(v, Value::List(_) | Value::Map(_)));
        Lists {
            sides: (0..n).map(|_| OnceLock::new()).collect(),
            params: long
                .map(|(name, _)| (name.clone(), OnceLock::new()))
                .collect(),
        }
    }

    pub(crate) fn side(&self, n: Nth) -> Option<&OnceLock<Side>> {
        self.sides.get(n.0)
    }

    pub(crate) fn param(&self, name: &str) -> Option<&OnceLock<V>> {
        self.params.get(name)
    }
}

/// The list that an `IN` looked into for the last row, and its set if that is made.
type Last = Option<(List, Option<ListSet>)>;

/// The lists that came with the last rows, by the numbers of the `IN`s that looked into them. All
/// rows that a clause makes of one row share its list, and come one after the other.
pub(crate) struct Recent(RefCell<Vec<Last>>);

impl Recent {
    /// `n`: how many `IN`s the statement has.
    pub(crate) fn new(n: usize) -> Self {
        Recent(RefCell::new((0..n).map(|_| None).collect()))
    }

    /// `x IN items` for the `IN` number `n`. Only a list that comes again is put into a set.
    pub(crate) fn contains(&self, n: Nth, x: &V, items: &List) -> Option<bool> {
        let mut recent = self.0.borrow_mut();
        // (A few items are compared faster than they are hashed.)
        let last = recent.get_mut(n.0).filter(|_| items.len() > 8);
        #[cfg(test)]
        let last = last.filter(|_| !probes::WALK.get());
        if let Some(last) = last {
            match last {
                Some((list, set)) if list.is(items) => {
                    return set
                        .get_or_insert_with(|| ListSet::new(&items.items()))
                        .contains(x);
                }
                _ => *last = Some((items.clone(), None)),
            }
        }
        poll_by(items.len() / 8);
        contains(x, &items.items())
    }
}

/// Switches and counters for tests.
#[cfg(test)]
pub(crate) mod probes {
    use std::cell::Cell;

    thread_local! {
        /// `IN` goes through the list, whatever it is.
        pub(crate) static WALK: Cell<bool> = const { Cell::new(false) };
        /// How many items of lists were gone through, to compare them or to put them into a set.
        pub(crate) static WALKED: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn count(items: usize) {
        WALKED.set(WALKED.get() + items);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use super::super::update::probes::REACHED;
    use super::super::{execute, query};
    use super::*;
    use crate::attrs::Attrs;
    use crate::graph::Graph;

    /// The rows that a clause makes of one row have its lists and maps in common, also after elements
    /// in them were deleted. So a row takes no more memory with a long list than with a short one.
    #[test]
    fn rows_share_the_lists_and_maps_of_earlier_clauses() {
        let mut g = Graph::directed();
        for i in 0..40 {
            g.add_node_with_attrs(&format!("n{i:02}"), [("k", Value::Int(i))])
                .unwrap();
        }
        let base = g.commit("nodes");
        let ids = Value::from((0..40).map(Value::Int).collect::<Vec<_>>());
        let map = Value::Map(Arc::new(Attrs::from([("ids".into(), ids.clone())])));
        let params = BTreeMap::from([("ids".to_string(), ids), ("map".to_string(), map)]);
        // The rows that reach the last clause, and how many lists or maps they have between them.
        for (text, rows, values) in [
            ("WITH $ids AS it MATCH (a) SET a.x = 1", 40, 1),
            ("MATCH (a) WITH a, $ids AS it SET a.x = 1", 40, 1),
            ("WITH $map AS it MATCH (a) SET a.x = 1", 40, 1),
            ("MATCH (a) WITH a, $map.ids AS it SET a.x = 1", 40, 1),
            (
                "MATCH (b) WITH collect(b) AS it MATCH (a) SET a.x = 1",
                40,
                1,
            ),
            ("UNWIND [[1, 2], [3]] AS it MATCH (a) SET a.x = 1", 80, 2),
            (
                "MATCH (b) WHERE b.k < 5 WITH collect(b) AS it \
                 MATCH (a) WHERE a.k > 4 DELETE it SET a.x = 1",
                35,
                1,
            ),
            (
                "MATCH (b) WHERE b.k < 5 WITH {all: collect(b)} AS it \
                 MATCH (a) WHERE a.k > 4 FOREACH (x IN it.all | DELETE x) SET a.x = 1",
                35,
                1,
            ),
        ] {
            execute(&mut base.branch(), text, &params).unwrap();
            let reached = REACHED.take();
            let mut found = BTreeSet::new();
            for row in &reached {
                let long = row
                    .iter()
                    .flatten()
                    .filter(|v| matches!(v, V::List(_) | V::Map(_)));
                found.extend(long.map(V::shared_at));
            }
            assert_eq!((reached.len(), found.len()), (rows, values), "{text}");
            assert!(!found.contains(&None), "{text}");
        }
        // What one row does with its list changes no other.
        for (text, expected) in [
            (
                "WITH [1] AS l UNWIND [2, 3] AS i RETURN l + i, [0] + l + l, l",
                "[1, 2], [0, 1, 1], [1]; [1, 3], [0, 1, 1], [1]",
            ),
            (
                "MATCH (b) WHERE b.k < 4 WITH collect(b) AS it MATCH (a) WHERE a.k IN [1, 2] \
                 DELETE a RETURN it, [x IN it WHERE x IS NOT NULL | x.k], {of: it}",
                "[\"n00\", null, null, \"n03\"], [0, 3], {\"of\": [\"n00\", null, null, \"n03\"]}; \
                 [\"n00\", null, null, \"n03\"], [0, 3], {\"of\": [\"n00\", null, null, \"n03\"]}",
            ),
        ] {
            let found = execute(&mut base.branch(), text, &params).unwrap().rows;
            let found = found.iter().map(|row| {
                let cells: Vec<String> = row.iter().map(Value::to_string).collect();
                cells.join(", ")
            });
            assert_eq!(found.collect::<Vec<_>>().join("; "), expected, "{text}");
        }
        let text = "WITH $ids AS ids MATCH (a) WHERE a.k IN ids RETURN count(*)";
        assert_eq!(
            query(&base, text, &params).unwrap().rows,
            [[Value::Int(40)]]
        );
    }

    /// The set of a list gives what going through the list gives, for every value: true, false and
    /// null.
    #[test]
    fn a_set_answers_like_its_list() {
        let list = |items: &[&V]| V::List(items.iter().copied().cloned().collect());
        let map = |key: &str, x: &V| V::Map([(Arc::from(key), x.clone())].into_iter().collect());
        let mut values = vec![V::Null, V::Bool(true), V::Bool(false), V::Str("".into())];
        values.extend([0, 1, 2, -1, i64::MAX, i64::MIN, (1 << 53) + 1].map(V::Int));
        values.extend([0.0, -0.0, 1.0, 1.5, -1.0, f64::NAN, -f64::NAN].map(V::Float));
        let two = 2f64;
        values.extend([two.powi(53), two.powi(63), -two.powi(63)].map(V::Float));
        values.extend([f64::INFINITY, f64::NEG_INFINITY].map(V::Float));
        values.extend(["1", "a", "true", "null"].map(|s| V::Str(s.into())));
        values.extend([V::Node(1), V::Node(2), V::Edge(1, 2), V::Edge(2, 1)]);
        let scalars = values.clone();
        values.push(list(&[]));
        for x in &scalars {
            values.extend([list(&[x]), map("k", x), map("l", x)]);
            for y in scalars.iter().step_by(3) {
                values.push(list(&[x, y]));
            }
        }
        let nested: Vec<V> = values.iter().skip(40).step_by(7).cloned().collect();
        values.extend(nested.iter().map(|x| list(&[x])));
        values.extend(nested.iter().map(|x| map("k", x)));
        let mut state = 688u64;
        let mut below = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as usize % n
        };
        let mut seen = [0; 3];
        for round in 0..300 {
            // Lists of any values, and such without a null.
            let n = [0, 1, 2, 5, 20, 80][below(6)];
            let pick = |i: usize| values[i].clone();
            let mut items: Vec<V> = (0..n).map(|_| pick(below(values.len()))).collect();
            if round % 2 == 0 {
                items.retain(|x| !matches!(x, V::Null));
            }
            let set = ListSet::new(&items);
            for x in &values {
                let expected = contains(x, &items);
                assert_eq!(set.contains(x), expected, "{x:?} IN {items:?}");
                seen[expected.map_or(2, usize::from)] += 1;
            }
            // What `items` gives is what something can equal, each once.
            let kept: Vec<&V> = set.items().collect();
            assert_eq!(kept.len(), set.len());
            for x in &items {
                let same = kept.iter().filter(|y| equal(x, y) == Some(true)).count();
                assert_eq!(same, usize::from(equal(x, x) == Some(true)), "{x:?}");
            }
        }
        assert!(seen.iter().all(|&n| n > 3000), "{seen:?}");
    }
}
