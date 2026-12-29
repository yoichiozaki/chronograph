//! The constants in the list of an `IN` as a set, so that a long list costs a solution one look and not a
//! comparison with every item.
//!
//! `?x IN (a, b)` is `?x = a || ?x = b`, and `=` compares values, not terms: `1` is equal to `1.0`. So every
//! kind of value has a key of its own here. Some literals cannot be compared, which is an error unless
//! another item is equal. Whether there is such an item follows from one fact about the list for each kind.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::expr::{Er, Typed, bad, decode, instant, typed};
use super::numeric::{Dec, Num};
use super::store::innermost;
use crate::rdf::xsd;

/// Constants, given by their node IDs.
#[derive(Clone, Debug, Default)]
pub(crate) struct Constants {
    /// Those that are equal to the same term only: IRIs, strings, and literals without a known value.
    terms: HashSet<Box<str>>,
    booleans: [bool; 2],
    numbers: Numbers,
    /// Date-times and dates, each without and with a time zone (see [`place`]).
    times: [[Times; 2]; 2],
    /// The innermost objects of the triple terms by the text before them.
    objects: HashMap<Box<str>, Constants>,
    /// Whether one of them is a literal without a language.
    literal: bool,
    /// Whether one of them is a literal without a known value: its datatype is unknown, or its text does not
    /// fit the datatype. It cannot be compared with any other literal without a language.
    opaque: bool,
}

/// Dates or times by their instants: in UTC if they have a time zone, or else local ones.
type Times = BTreeMap<(i128, String), xsd::Value>;

impl Constants {
    pub(crate) fn insert(&mut self, id: &str) {
        let (before, id) = innermost(id);
        if !before.is_empty() {
            return self.objects.entry(before.into()).or_default().insert(id);
        }
        let value = typed(&decode(id));
        self.literal |= !matches!(value, Typed::Resource | Typed::Lang(..));
        self.opaque |= matches!(value, Typed::Opaque);
        match value {
            Typed::Num(n) => self.numbers.insert(&n),
            Typed::Bool(b) => self.booleans[usize::from(b)] = true,
            Typed::DateTime(t) | Typed::Date(t) => {
                let [kind, zone] = place(&t);
                self.times[kind][zone].insert(instant(&t), t);
            }
            Typed::Str(_)
            | Typed::Lang(..)
            | Typed::Opaque
            | Typed::Resource
            | Typed::Triple(_) => {
                self.terms.insert(id.into());
            }
        }
    }

    /// Whether the value with this node ID is equal to one of the constants. An error if it is not, but
    /// cannot be compared with one of them.
    pub(crate) fn contains(&self, id: &str) -> Er<bool> {
        let (before, id) = innermost(id);
        if !before.is_empty() {
            // Triple terms with another subject or predicate are different, whatever the objects are.
            let objects = self.objects.get(before);
            return objects.map_or(Ok(false), |objects| objects.contains(id));
        }
        let value = typed(&decode(id));
        let found = match &value {
            Typed::Num(n) => self.numbers.contains(n),
            Typed::Bool(b) => self.booleans[usize::from(*b)],
            Typed::DateTime(t) | Typed::Date(t) => {
                let [kind, zone] = place(t);
                self.times[kind][zone].contains_key(&instant(t))
            }
            _ => self.terms.contains(id),
        };
        if found {
            return Ok(true);
        }
        let fails = match &value {
            Typed::Resource | Typed::Triple(_) | Typed::Lang(..) => false,
            Typed::Opaque => self.literal,
            Typed::DateTime(t) | Typed::Date(t) => self.opaque || self.is_undecided(t),
            _ => self.opaque,
        };
        if fails { bad() } else { Ok(false) }
    }

    /// Whether a date or a time cannot be compared with one of the constants. That is so if only one of the
    /// two has a time zone and they are near to each other ([`xsd::compare`]), so the nearest ones tell.
    fn is_undecided(&self, t: &xsd::Value) -> bool {
        let ([kind, zone], at) = (place(t), instant(t));
        let others = &self.times[kind][1 - zone];
        let before = others.range::<(i128, String), _>(..=&at).next_back();
        let after = others.range::<(i128, String), _>(&at..).next();
        let mut nearest = before.into_iter().chain(after);
        nearest.any(|(_, other)| xsd::equal(t, other).is_none())
    }
}

/// Where a date or a time is in [`Constants::times`].
fn place(t: &xsd::Value) -> [usize; 2] {
    let (is_date, zone) = match t {
        xsd::Value::Date(d) => (true, d.tz),
        xsd::Value::DateTime(t) => (false, t.date.tz),
        _ => unreachable!("a date or a date-time"),
    };
    [usize::from(is_date), usize::from(zone.is_some())]
}

/// Numbers. Two of them are compared in the wider type of the two ([`Num::compare`]), so each is here in its
/// own type and in every wider one.
#[derive(Clone, Debug, Default)]
struct Numbers {
    /// Integers and decimals.
    exact: HashSet<Dec>,
    /// By the bits as `xsd:float`: whether one of them has this type.
    float: HashMap<u32, bool>,
    /// By the bits as `xsd:double`: whether one of them has this type.
    double: HashMap<u64, bool>,
    /// The widest type of them.
    widest: u8,
}

/// The types by their ranks ([`Num::rank`]). An integer is a decimal here.
const DECIMAL: u8 = 1;
const FLOAT: u8 = 2;
const DOUBLE: u8 = 3;

impl Numbers {
    fn insert(&mut self, n: &Num) {
        if n.to_f64().is_nan() {
            // It is equal to nothing.
            return;
        }
        let own = n.rank().max(DECIMAL);
        self.widest = self.widest.max(own);
        if own == DECIMAL {
            self.exact.extend(n.to_dec());
        }
        if own <= FLOAT {
            *self.float.entry(float_bits(n)).or_default() |= own == FLOAT;
        }
        *self.double.entry(double_bits(n)).or_default() |= own == DOUBLE;
    }

    fn contains(&self, n: &Num) -> bool {
        let own = n.rank().max(DECIMAL);
        // Two numbers are compared in a type that one of them has.
        let has = |found: Option<&bool>, to: u8| found.is_some_and(|there| *there || own == to);
        (own..=own.max(self.widest)).any(|to| match to {
            DECIMAL => n.to_dec().is_some_and(|n| self.exact.contains(&n)),
            FLOAT => has(self.float.get(&float_bits(n)), to),
            _ => has(self.double.get(&double_bits(n)), to),
        })
    }
}

/// The bits of a number as `xsd:float`, the same ones for both zeros.
fn float_bits(n: &Num) -> u32 {
    (n.to_f32() + 0.0).to_bits()
}

/// The bits of a number as `xsd:double`, the same ones for both zeros.
fn double_bits(n: &Num) -> u64 {
    (n.to_f64() + 0.0).to_bits()
}
