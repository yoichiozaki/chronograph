//! The maintained result of a stage: the rows in the order the query gives them, and for
//! aggregation or `DISTINCT` the groups with their members.
//!
//! Every row of the result is an entry of one persistent ordered map, `out`, keyed by its
//! `ORDER BY` values (if any) and then by the key of its first match, which is exactly the
//! order of a fresh evaluation: the query sorts its rows stably, and without `ORDER BY` gives
//! them in the order of their first match. `SKIP` and `LIMIT` are applied when the result is
//! read (`O(log n)` to reach the first row of the page): by whoever asks for it, or by the next
//! stage. What the `WHERE` of a `WITH` says of a row is kept with it, for the next stage.
//!
//! * **Plain** stages (no aggregate, no `DISTINCT`): one row per match, with its values and
//!   sort keys evaluated when the match is found.
//! * **Grouped** stages: a persistent map of groups (by the values of the items without
//!   aggregates; `DISTINCT` groups by every item), each with its members (key ↦ row of
//!   bindings) and the state of its counted aggregates. `count(*)`, `count(x)` and `sum(x)` of
//!   integers are maintained through counts; a changed group's row is evaluated like the query
//!   evaluates it, on its first member's row, with those aggregates substituted and every other
//!   aggregate (`min`, `max`, `avg`, `collect`, `DISTINCT`, `sum` of floats) computed from the
//!   members, in key order.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use super::super::analysis::has_aggregate;
use super::super::eval::{Cx, Scope};
use super::super::exec::{ProjectOp, Row};
use super::super::syntax::{BinOp, Expr};
use super::super::value::{Key, Slots, V, cmp_total, err, truth};

use super::keys::{MatchKey, Order, OutKey, Values};
use super::search::{Res, Stop};
use super::shape::{Agg, argument};
use super::view::HandleView;
use crate::attrs::Value;
use crate::cancel::{self, Large, Ticker, poll};
use crate::pmap::PMap;
use crate::symbols::NamesView;

/// The bindings of a match (one value per variable slot).
pub(crate) type Bindings = Arc<Vec<Option<V>>>;

/// The state of one counted aggregate of a group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Count {
    /// Members whose value is not null (`count(x)`).
    non_null: u64,
    /// The exact total of the integer values (`sum`).
    ints: i128,
    /// Members whose value is a float, or neither a number nor null (`sum`).
    floats: u64,
    others: u64,
    /// Members whose argument raised an error: the query raises it only if it evaluates the
    /// aggregate, so the group's value is then computed like the query computes it.
    errors: u64,
}

impl Count {
    fn apply(&mut self, kind: Agg, value: &Option<V>, sign: i8) {
        let up = |n: &mut u64| {
            *n = if sign > 0 { *n + 1 } else { *n - 1 };
        };
        let Some(v) = value else {
            up(&mut self.errors);
            return;
        };
        match kind {
            Agg::NonNull if !matches!(v, V::Null) => up(&mut self.non_null),
            Agg::Sum => match v {
                V::Int(i) => self.ints += i128::from(sign) * i128::from(*i),
                V::Float(_) => up(&mut self.floats),
                V::Null => {}
                _ => up(&mut self.others),
            },
            _ => {}
        }
    }

    /// The aggregate's value when the counts determine it (as the query would compute it).
    fn value(&self, kind: Agg, members: usize) -> Option<V> {
        if self.errors > 0 {
            return None;
        }
        match kind {
            Agg::Rows => Some(V::Int(members as i64)),
            Agg::NonNull => Some(V::Int(self.non_null as i64)),
            Agg::Sum if self.floats == 0 && self.others == 0 => {
                i64::try_from(self.ints).ok().map(V::Int)
            }
            _ => None,
        }
    }
}

/// One group of a grouped query.
#[derive(Clone)]
pub(crate) struct Group {
    pub(crate) members: PMap<MatchKey, Bindings>,
    /// One count per aggregate call (unused for recomputed ones).
    pub(crate) counts: Vec<Count>,
    /// The position of the group's row in the result.
    pub(crate) out: Option<OutKey>,
}

/// The rows of the result in order, and the groups of a grouped stage.
#[derive(Clone)]
pub(crate) struct Body {
    pub(crate) out: PMap<OutKey, Values>,
    pub(crate) groups: Option<PMap<Values, Arc<Group>>>,
}

/// The projection of a stage and the order of its rows, as one build or update uses them.
pub(crate) struct Ctx<'p> {
    pub(crate) ret: &'p ProjectOp,
    pub(crate) slots: &'p Slots,
    pub(crate) width: usize,
    /// Aggregate calls and how they are maintained (grouped stages).
    pub(crate) aggs: Vec<(&'p Expr, Agg)>,
    pub(crate) grouped: bool,
    /// Whether every item aggregates: one group, which exists even without matches.
    pub(crate) global: bool,
    pub(crate) order: Arc<Order>,
}

/// The names of the values substituted for counted aggregates (they cannot collide with a
/// variable: names starting with NUL are not maintained).
fn alias(k: usize) -> String {
    format!("\0{k}")
}

/// `e` with the aggregate calls listed in `subs` (by address) replaced by their aliases.
fn substitute(e: &Expr, subs: &[(*const Expr, String)]) -> Expr {
    if let Some((_, name)) = subs.iter().find(|(p, _)| std::ptr::eq(*p, e)) {
        return Expr::Var(name.clone());
    }
    let s = |x: &Expr| Box::new(substitute(x, subs));
    let opt = |x: &Option<Box<Expr>>| x.as_ref().map(|x| s(x));
    let operands = |xs: &[(BinOp, Expr)]| -> Vec<(BinOp, Expr)> {
        xs.iter()
            .map(|(op, x)| (*op, substitute(x, subs)))
            .collect()
    };
    match e {
        Expr::Lit(_) | Expr::Null | Expr::Param(_) | Expr::Var(_) | Expr::Exists(_) => e.clone(),
        Expr::Prop(x, key) => Expr::Prop(s(x), key.clone()),
        Expr::Index(a, b) => Expr::Index(s(a), s(b)),
        Expr::Slice(x, a, b) => Expr::Slice(s(x), opt(a), opt(b)),
        Expr::List(xs) => Expr::List(xs.iter().map(|x| substitute(x, subs)).collect()),
        Expr::Map(xs) => Expr::Map(
            xs.iter()
                .map(|(k, x)| (k.clone(), substitute(x, subs)))
                .collect(),
        ),
        Expr::Neg(x) => Expr::Neg(s(x)),
        Expr::Not(x) => Expr::Not(s(x)),
        Expr::Chain(first, rest) => Expr::Chain(s(first), operands(rest)),
        Expr::Compare(first, rest) => Expr::Compare(s(first), operands(rest)),
        Expr::IsNull(x, negated) => Expr::IsNull(s(x), *negated),
        Expr::HasLabels(x, labels) => Expr::HasLabels(s(x), labels.clone()),
        Expr::Call {
            name,
            distinct,
            star,
            args,
        } => Expr::Call {
            name: name.clone(),
            distinct: *distinct,
            star: *star,
            args: args.iter().map(|a| substitute(a, subs)).collect(),
        },
        Expr::Case {
            operand,
            whens,
            default,
        } => Expr::Case {
            operand: opt(operand),
            whens: whens
                .iter()
                .map(|(w, t)| (substitute(w, subs), substitute(t, subs)))
                .collect(),
            default: opt(default),
        },
        Expr::ListComp {
            var,
            list,
            filter,
            map,
        } => Expr::ListComp {
            var: var.clone(),
            list: s(list),
            filter: opt(filter),
            map: opt(map),
        },
        Expr::Quantified {
            kind,
            var,
            list,
            pred,
        } => Expr::Quantified {
            kind: *kind,
            var: var.clone(),
            list: s(list),
            pred: s(pred),
        },
    }
}

impl Ctx<'_> {
    /// What the `WHERE` of the projection says of a row, whose columns and other variables
    /// `scope` has: true, false, or null for an error, which the query raises only if it takes the
    /// row into its page. (`None` without a `WHERE`.)
    fn verdict(&self, cx: &Cx<'_, HandleView<'_>>, scope: &Scope<'_>) -> Option<V> {
        let filter = self.ret.filter.as_ref()?;
        let value = cx.eval(filter, scope, None);
        Some(match value.and_then(|v| truth(&v, "WHERE")) {
            Ok(holds) => V::Bool(holds == Some(true)),
            Err(_) => V::Null,
        })
    }

    /// The position of a plain stage's row from its match, evaluating only what the position
    /// needs (nothing without `ORDER BY`).
    pub(crate) fn plain_key(
        &self,
        cx: &Cx<'_, HandleView<'_>>,
        key: MatchKey,
        row: &Row,
    ) -> Res<OutKey> {
        if self.ret.order.is_empty() {
            return Ok(OutKey {
                sort: Vec::new().into(),
                at: key,
            });
        }
        Ok(self.plain(cx, key, row)?.0)
    }

    /// The row of a plain stage's match: its values and its position.
    pub(crate) fn plain(
        &self,
        cx: &Cx<'_, HandleView<'_>>,
        key: MatchKey,
        row: &Row,
    ) -> Res<(OutKey, Values)> {
        let scope = Scope::new(row, self.slots);
        let mut values = self
            .ret
            .items
            .iter()
            .map(|(e, _)| cx.eval(e, &scope, None))
            .collect::<crate::error::Result<Vec<V>>>()?;
        let mut sort = Vec::new();
        if !self.ret.order.is_empty() || self.ret.filter.is_some() {
            let aliases = self.columns(&values);
            let scope = Scope {
                aliases: Some(&aliases),
                ..scope
            };
            for (e, _) in &self.ret.order {
                sort.push(cx.eval(e, &scope, None)?);
            }
            values.extend(self.verdict(cx, &scope));
        }
        Ok((
            OutKey {
                sort: sort.into(),
                at: key,
            },
            values.into(),
        ))
    }

    fn columns(&self, values: &[V]) -> HashMap<String, V> {
        self.ret
            .items
            .iter()
            .map(|(_, c)| c.clone())
            .zip(values.iter().cloned())
            .collect()
    }

    /// The grouping values of a match (every item of a `DISTINCT` projection).
    pub(crate) fn group_key(&self, cx: &Cx<'_, HandleView<'_>>, row: &Row) -> Res<Values> {
        let scope = Scope::new(row, self.slots);
        let mut out = Vec::new();
        for (e, _) in &self.ret.items {
            if !self.ret.aggregating || !has_aggregate(e) {
                out.push(cx.eval(e, &scope, None)?);
            }
        }
        Ok(out.into())
    }

    /// The arguments of the counted aggregates for one member (`None` where the argument
    /// raised an error, which the query raises only if it evaluates that aggregate).
    pub(crate) fn arguments(&self, cx: &Cx<'_, HandleView<'_>>, row: &Row) -> Vec<Option<V>> {
        let scope = Scope::new(row, self.slots);
        self.aggs
            .iter()
            .map(|(e, kind)| match (kind, argument(e)) {
                (Agg::NonNull | Agg::Sum, Some(arg)) => cx.eval(arg, &scope, None).ok(),
                _ => Some(V::Null),
            })
            .collect()
    }

    /// Adds (`sign` 1) or removes (-1) a member's arguments to a group's counts.
    pub(crate) fn count(&self, counts: &mut [Count], args: &[Option<V>], sign: i8) {
        for (k, (_, kind)) in self.aggs.iter().enumerate() {
            if matches!(kind, Agg::NonNull | Agg::Sum) {
                counts[k].apply(*kind, &args[k], sign);
            }
        }
    }

    /// The row of a group and its position, evaluated like the query evaluates it.
    pub(crate) fn group_row(
        &self,
        cx: &Cx<'_, HandleView<'_>>,
        group: &Group,
    ) -> Res<(OutKey, Values)> {
        let empty: Row = vec![None; self.width];
        let first = group.members.first();
        let row: &Row = first.map_or(&empty, |(_, r)| &**r);
        let nothing = || MatchKey {
            input: None,
            choices: Vec::new().into(),
        };
        let at = first.map_or_else(nothing, |(k, _)| k.clone());
        let members = group.members.len();
        let mut aliases: HashMap<String, V> = HashMap::new();
        let mut subs: Vec<(*const Expr, String)> = Vec::new();
        for (k, (e, kind)) in self.aggs.iter().enumerate() {
            if let Some(v) = group.counts[k].value(*kind, members) {
                aliases.insert(alias(k), v);
                subs.push((*e as *const Expr, alias(k)));
            }
        }
        // The members' rows, in key order, for the aggregates computed from them.
        let rows: Vec<&Row> = if subs.len() < self.aggs.len() {
            group.members.iter().map(|(_, r)| &**r).collect()
        } else {
            Vec::new()
        };
        let group_rows = self.ret.aggregating.then_some(&rows[..]);
        let eval = |e: &Expr, scope: &Scope<'_>| {
            if subs.is_empty() {
                cx.eval(e, scope, group_rows)
            } else {
                cx.eval(&substitute(e, &subs), scope, group_rows)
            }
        };
        let scope = Scope {
            aliases: Some(&aliases),
            ..Scope::new(row, self.slots)
        };
        let mut values = self
            .ret
            .items
            .iter()
            .map(|(e, _)| eval(e, &scope))
            .collect::<crate::error::Result<Vec<V>>>()?;
        let mut sort = Vec::new();
        if !self.ret.order.is_empty() || self.ret.filter.is_some() {
            let mut columns = self.columns(&values);
            columns.extend(aliases.iter().map(|(k, v)| (k.clone(), v.clone())));
            let scope = Scope {
                aliases: Some(&columns),
                ..Scope::new(&empty, self.slots)
            };
            for (e, _) in &self.ret.order {
                sort.push(eval(e, &scope)?);
            }
            values.extend(self.verdict(cx, &scope));
        }
        Ok((
            OutKey {
                sort: sort.into(),
                at,
            },
            values.into(),
        ))
    }
}

/// The order of groups: their values in the total order of grouping and `DISTINCT`.
pub(crate) fn group_cmp(a: &Values, b: &Values) -> Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let o = cmp_total(x, y);
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// A strict total order on values, consistent with exact equality (integers and floats are
/// different values, floats compare by their bits): the order of change feeds.
pub(crate) fn strict(a: &V, b: &V) -> Ordering {
    fn rank(v: &V) -> u8 {
        match v {
            V::Null => 0,
            V::Bool(_) => 1,
            V::Int(_) => 2,
            V::Float(_) => 3,
            V::Str(_) => 4,
            V::List(_) => 5,
            V::Map(_) => 6,
            V::Node(_) => 7,
            V::Edge(..) => 8,
        }
    }
    match (a, b) {
        (V::Bool(x), V::Bool(y)) => x.cmp(y),
        (V::Int(x), V::Int(y)) => x.cmp(y),
        (V::Float(x), V::Float(y)) => x.total_cmp(y),
        (V::Str(x), V::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
        (V::List(x), V::List(y)) => rows(x, y),
        (V::Map(x), V::Map(y)) => {
            for ((kx, vx), (ky, vy)) in x.iter().zip(y.iter()) {
                let o = kx
                    .as_bytes()
                    .cmp(ky.as_bytes())
                    .then_with(|| strict(vx, vy));
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
        (V::Node(x), V::Node(y)) => x.cmp(y),
        (V::Edge(a1, b1), V::Edge(a2, b2)) => (a1, b1).cmp(&(a2, b2)),
        _ => rank(a).cmp(&rank(b)),
    }
}

/// [`strict`] for rows.
pub(crate) fn rows(a: &[V], b: &[V]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = strict(x, y);
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// The multiset difference from `old` to `new`: the rows of `new` that `old` lacks and the rows
/// of `old` that `new` lacks, each list in the order of [`rows`].
pub(crate) fn difference(old: &[Values], new: &[Values]) -> (Vec<Values>, Vec<Values>) {
    let ticker = Ticker::new();
    let mut a: Vec<&Values> = old.iter().collect();
    let mut b: Vec<&Values> = new.iter().collect();
    cancel::stable_sort_by(&mut a, |x, y| rows(x, y));
    cancel::stable_sort_by(&mut b, |x, y| rows(x, y));
    let (mut added, mut removed) = (Vec::new(), Vec::new());
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        ticker.tick();
        let o = match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) => rows(x, y),
            (Some(_), None) => Ordering::Less,
            _ => Ordering::Greater,
        };
        match o {
            Ordering::Less => {
                removed.push(a[i].clone());
                i += 1;
            }
            Ordering::Greater => {
                added.push(b[j].clone());
                j += 1;
            }
            Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    (added, removed)
}

/// A value as a query returns it: nodes as IDs, edges as `[u, v]` lists.
pub(crate) fn output(v: &V, names: &NamesView) -> Value {
    poll();
    match v {
        V::Null => Value::Null,
        V::Bool(b) => Value::Bool(*b),
        V::Int(i) => Value::Int(*i),
        V::Float(x) => Value::Float(*x),
        V::Str(s) => Value::Str(s.clone()),
        V::List(items) => Value::from(items.iter().map(|x| output(x, names)).collect::<Vec<_>>()),
        V::Map(map) => Value::Map(Arc::new(
            map.iter()
                .map(|(k, x)| (k.clone(), output(x, names)))
                .collect(),
        )),
        V::Node(n) => Value::Str(names.arc(*n)),
        V::Edge(u, w) => Value::from(vec![Value::Str(names.arc(*u)), Value::Str(names.arc(*w))]),
    }
}

/// A row in the form a query returns it, as values (nodes as IDs, edges as lists of two IDs),
/// so that rows of results of any kind compare by content.
pub(crate) fn normal(row: &[V], names: &NamesView) -> Values {
    row.iter()
        .map(|v| V::from_value(&output(v, names)))
        .collect()
}

/// Changes of the rows of the result: entries removed from and inserted into `out`. A row that an
/// update evaluated again is in both, also if it is the same as before.
#[derive(Default)]
pub(crate) struct Moves {
    pub(crate) removed: Vec<(OutKey, Values)>,
    pub(crate) added: Vec<(OutKey, Values)>,
    pub(crate) copies: u64,
    pub(crate) groups: u64,
}

impl Body {
    /// The result of a full evaluation: the matches with their keys and bindings.
    pub(crate) fn build(
        ctx: &Ctx<'_>,
        cx: &Cx<'_, HandleView<'_>>,
        found: Vec<(MatchKey, Row)>,
    ) -> Res<Body> {
        let ticker = Ticker::new();
        if !ctx.grouped {
            let mut entries = Large::new(Vec::with_capacity(found.len()));
            for (key, row) in Large::new(found.into_iter()).by_ref() {
                ticker.tick();
                entries.push(ctx.plain(cx, key, &row)?);
            }
            cancel::stable_sort_by(&mut entries, |a, b| ctx.order.rows(&a.0, &b.0));
            return Ok(Body {
                out: PMap::from_sorted(entries.into_inner()),
                groups: None,
            });
        }
        type Groups = BTreeMap<Key, (Values, Vec<(MatchKey, Row)>)>;
        let mut groups: Large<Groups> = Large::new(BTreeMap::new());
        for (key, row) in Large::new(found.into_iter()).by_ref() {
            ticker.tick();
            let values = ctx.group_key(cx, &row)?;
            groups
                .entry(Key(values.to_vec()))
                .or_insert_with(|| (values, Vec::new()))
                .1
                .push((key, row));
        }
        if ctx.global && groups.is_empty() {
            groups.insert(Key(Vec::new()), (Vec::new().into(), Vec::new()));
        }
        let mut out = Vec::with_capacity(groups.len());
        let mut all = Vec::with_capacity(groups.len());
        for (_, (values, mut members)) in groups.into_inner() {
            cancel::stable_sort_by(&mut members, |a, b| ctx.order.matches(&a.0, &b.0));
            let mut counts = vec![Count::default(); ctx.aggs.len()];
            for (_, row) in &members {
                ticker.tick();
                ctx.count(&mut counts, &ctx.arguments(cx, row), 1);
            }
            let mut group = Group {
                members: PMap::from_sorted(
                    members.into_iter().map(|(k, r)| (k, Arc::new(r))).collect(),
                ),
                counts,
                out: None,
            };
            let (at, row) = ctx.group_row(cx, &group)?;
            group.out = Some(at.clone());
            out.push((at, row));
            all.push((values, Arc::new(group)));
        }
        cancel::stable_sort_by(&mut out, |a, b| ctx.order.rows(&a.0, &b.0));
        Ok(Body {
            out: PMap::from_sorted(out),
            groups: Some(PMap::from_sorted(all)),
        })
    }

    /// Applies the matches lost (found on the previous version, with `old`) and gained (found
    /// on the target, with `new`).
    pub(crate) fn update(
        &self,
        ctx: &Ctx<'_>,
        old: &Cx<'_, HandleView<'_>>,
        new: &Cx<'_, HandleView<'_>>,
        lost: Vec<(MatchKey, Row)>,
        gained: Vec<(MatchKey, Row)>,
    ) -> Res<(Body, Moves)> {
        let ticker = Ticker::new();
        let mut body = self.clone();
        let mut moves = Moves::default();
        let out_cmp = |a: &OutKey, b: &OutKey| ctx.order.rows(a, b);
        let Some(groups) = body.groups.as_mut() else {
            for (key, row) in lost {
                ticker.tick();
                let at = ctx.plain_key(old, key, &row)?;
                let entry = body
                    .out
                    .remove(&at, &out_cmp, &mut moves.copies)
                    .ok_or_else(inconsistent)?;
                moves.removed.push(entry);
            }
            for (key, row) in gained {
                ticker.tick();
                let (at, values) = ctx.plain(new, key, &row)?;
                body.out
                    .insert(at.clone(), values.clone(), &out_cmp, &mut moves.copies);
                moves.added.push((at, values));
            }
            return Ok((body, moves));
        };
        // The changes of every touched group: members removed, then members added.
        type Touched = (
            Values,
            Vec<(MatchKey, Vec<Option<V>>)>,
            Vec<(MatchKey, Row)>,
        );
        let mut touched: BTreeMap<Key, Touched> = BTreeMap::new();
        for (key, row) in lost {
            ticker.tick();
            let values = ctx.group_key(old, &row)?;
            let args = ctx.arguments(old, &row);
            touched
                .entry(Key(values.to_vec()))
                .or_insert_with(|| (values, Vec::new(), Vec::new()))
                .1
                .push((key, args));
        }
        for (key, row) in gained {
            ticker.tick();
            let values = ctx.group_key(new, &row)?;
            touched
                .entry(Key(values.to_vec()))
                .or_insert_with(|| (values, Vec::new(), Vec::new()))
                .2
                .push((key, row));
        }
        let match_cmp = |a: &MatchKey, b: &MatchKey| ctx.order.matches(a, b);
        // First every touched group loses its row (a match that moves between groups keeps its
        // key, so the row of the group it joins may take the position of the row of the group
        // it left), then the groups that remain get their new rows.
        let mut updated = Vec::with_capacity(touched.len());
        for (_, (values, removed, added)) in touched {
            moves.groups += 1;
            let mut group = match groups.get(&values, &group_cmp) {
                Some(g) => (**g).clone(),
                None => Group {
                    members: PMap::new(),
                    counts: vec![Count::default(); ctx.aggs.len()],
                    out: None,
                },
            };
            for (key, args) in removed {
                ticker.tick();
                group
                    .members
                    .remove(&key, &match_cmp, &mut moves.copies)
                    .ok_or_else(inconsistent)?;
                ctx.count(&mut group.counts, &args, -1);
            }
            for (key, row) in added {
                ticker.tick();
                ctx.count(&mut group.counts, &ctx.arguments(new, &row), 1);
                group
                    .members
                    .insert(key, Arc::new(row), &match_cmp, &mut moves.copies);
            }
            if let Some(at) = group.out.take() {
                let entry = body
                    .out
                    .remove(&at, &out_cmp, &mut moves.copies)
                    .ok_or_else(inconsistent)?;
                moves.removed.push(entry);
            }
            updated.push((values, group));
        }
        for (values, mut group) in updated {
            ticker.tick();
            if group.members.len() == 0 && !ctx.global {
                groups
                    .remove(&values, &group_cmp, &mut moves.copies)
                    .ok_or_else(inconsistent)?;
                continue;
            }
            let (at, row) = ctx.group_row(new, &group)?;
            body.out
                .insert(at.clone(), row.clone(), &out_cmp, &mut moves.copies);
            moves.added.push((at.clone(), row));
            group.out = Some(at);
            groups.insert(values, Arc::new(group), &group_cmp, &mut moves.copies);
        }
        Ok((body, moves))
    }
}

/// Whether two rows with the same first match, of different versions, are at the same position: the
/// rows that they go on from may have moved.
fn same_place(a: &OutKey, b: &OutKey) -> bool {
    rows(&a.sort, &b.sort).is_eq()
        && match (&a.at.input, &b.at.input) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || same_place(a, b),
            _ => true,
        }
}

/// A row that a stage goes on from: its position in the stage before, and its values.
pub(crate) type Entry = (Arc<OutKey>, Values);

/// The rows of a stage that the query goes on with or returns: a page of them, without those that
/// the `WHERE` of the projection refuses.
#[derive(Clone, Copy)]
pub(crate) struct Page<'b> {
    pub(crate) body: &'b Body,
    pub(crate) skip: usize,
    pub(crate) limit: Option<usize>,
    /// Whether the last cell of every row says what the `WHERE` does.
    pub(crate) filtered: bool,
}

impl<'b> Page<'b> {
    /// The page of `body` that the projection `op` takes.
    pub(crate) fn new(body: &'b Body, op: &ProjectOp) -> Self {
        Page {
            body,
            skip: op.page.0,
            limit: op.page.1,
            filtered: op.filter.is_some(),
        }
    }

    fn window(&self) -> Range<usize> {
        let n = self.body.out.len();
        let start = self.skip.min(n);
        start..self.limit.map_or(n, |l| start.saturating_add(l).min(n))
    }

    /// Whether the `WHERE` lets a row of the page pass.
    fn passes(&self, values: &Values) -> Res<bool> {
        match values.last() {
            Some(V::Bool(holds)) if self.filtered => Ok(*holds),
            _ if self.filtered => Err(Stop::Fail(err("the WHERE of a WITH raises an error"))),
            _ => Ok(true),
        }
    }

    fn range(
        &self,
        rows: Range<usize>,
    ) -> impl Iterator<Item = (&'b OutKey, &'b Values)> + use<'b> {
        self.body.out.iter_from(rows.start).take(rows.len())
    }

    pub(crate) fn len(&self) -> usize {
        self.window().len()
    }

    /// The rows of the page, whether they pass or not.
    pub(crate) fn rows(&self) -> impl Iterator<Item = (&'b OutKey, &'b Values)> + use<'b> {
        self.range(self.window())
    }

    /// The rows that the query goes on with.
    pub(crate) fn entries(&self) -> Res<Vec<Entry>> {
        let ticker = Ticker::new();
        let mut out = Vec::new();
        for (at, values) in self.rows() {
            ticker.tick();
            if self.passes(values)? {
                out.push((Arc::new(at.clone()), values.clone()));
            }
        }
        Ok(out)
    }

    /// The first and the last row of the page.
    fn ends(&self) -> Option<(&'b OutKey, &'b OutKey)> {
        let rows = self.window();
        let at = |i: usize| self.body.out.iter_from(i).next().map(|(at, _)| at);
        (!rows.is_empty()).then(|| {
            (
                at(rows.start).expect("a row"),
                at(rows.end - 1).expect("a row"),
            )
        })
    }

    /// The rows of the page that are not among `moved`, and before or behind the ends of another
    /// page of the same rows. `O(log n)` and the number of rows in question.
    fn outside(
        &self,
        ends: Option<(&OutKey, &OutKey)>,
        moved: &HashSet<&MatchKey>,
        order: &Order,
    ) -> Vec<(&'b OutKey, &'b Values)> {
        let rows = self.window();
        let (first, behind) = ends.map_or((rows.end, rows.end), |(first, last)| {
            let out = &self.body.out;
            (
                out.partition_point(&|k| order.rows(k, first).is_lt()),
                out.partition_point(&|k| order.rows(k, last).is_le()),
            )
        });
        let before = rows.start..first.clamp(rows.start, rows.end);
        let after = behind.clamp(before.end, rows.end)..rows.end;
        let all = self.range(before).chain(self.range(after));
        all.filter(|(at, _)| !moved.contains(&at.at)).collect()
    }
}

/// The rows that the query goes on with in only one of two versions, or whose elements changed.
#[derive(Default)]
pub(crate) struct Delta {
    pub(crate) lost: Vec<Entry>,
    pub(crate) gained: Vec<Entry>,
}

impl Delta {
    /// The difference of two pages of one stage, given how its rows moved.
    pub(crate) fn of(
        old: Page<'_>,
        new: Page<'_>,
        moves: Moves,
        order: &Order,
        clean: &impl Fn(&V) -> bool,
    ) -> Res<Delta> {
        let mut out = Delta::default();
        if (old.skip, old.limit) == (0, None) {
            for (page, from, to) in [
                (old, moves.removed, &mut out.lost),
                (new, moves.added, &mut out.gained),
            ] {
                for (at, values) in from {
                    if page.passes(&values)? {
                        to.push((Arc::new(at), values));
                    }
                }
            }
        } else {
            let (first, last) = (old.ends(), new.ends());
            for (page, own, other, from, to) in [
                (old, first, last, &moves.removed, &mut out.lost),
                (new, last, first, &moves.added, &mut out.gained),
            ] {
                let moved: HashSet<&MatchKey> = from.iter().map(|(at, _)| &at.at).collect();
                let within = |at: &OutKey| {
                    own.is_some_and(|(a, b)| order.rows(a, at).is_le() && order.rows(at, b).is_le())
                };
                let moved_here = from.iter().filter(|(at, _)| within(at));
                let moved_here = moved_here.map(|(at, values)| (at, values));
                for (at, values) in moved_here.chain(page.outside(other, &moved, order)) {
                    if page.passes(values)? {
                        to.push((Arc::new(at.clone()), values.clone()));
                    }
                }
            }
        }
        out.cancel(clean);
        Ok(out)
    }

    /// Drops the rows that are the same on both sides, unless one has a value that is not `clean`:
    /// what follows would come to the same result for them.
    fn cancel(&mut self, clean: &impl Fn(&V) -> bool) {
        let ticker = Ticker::new();
        let same = |a: &Entry, b: &Entry| {
            ticker.tick();
            same_place(&a.0, &b.0) && rows(&a.1, &b.1).is_eq() && a.1.iter().all(clean)
        };
        let gained: HashMap<&MatchKey, &Entry> = self.gained.iter().map(|e| (&e.0.at, e)).collect();
        let unchanged = |e: &&Entry| gained.get(&e.0.at).is_some_and(|other| same(e, other));
        let unchanged = self.lost.iter().filter(unchanged);
        let unchanged: HashSet<MatchKey> = unchanged.map(|e| e.0.at.clone()).collect();
        self.lost.retain(|e| !unchanged.contains(&e.0.at));
        self.gained.retain(|e| !unchanged.contains(&e.0.at));
    }
}

/// A row that a stage goes on from, by a node in one of its columns.
#[derive(Clone)]
pub(crate) struct Anchor {
    column: usize,
    node: u32,
    at: Arc<OutKey>,
}

/// The rows that a stage goes on from, for each column at which its patterns start or end and that
/// holds a node: a search back from a changed element that ends there finds the rows.
pub(crate) type Anchors = PMap<Anchor, Values>;

fn anchors_of(columns: &[usize], entry: &Entry) -> impl Iterator<Item = Anchor> {
    let (at, values) = entry;
    columns
        .iter()
        .filter_map(move |&column| match values[column] {
            V::Node(node) => Some(Anchor {
                column,
                node,
                at: at.clone(),
            }),
            _ => None,
        })
}

fn anchor_order(order: &Order, a: &Anchor, b: &Anchor) -> Ordering {
    let place = |x: &Anchor| (x.column, x.node);
    place(a)
        .cmp(&place(b))
        .then_with(|| order.rows(&a.at, &b.at))
}

/// The anchors of the rows `entries`, whose order is `order`, at `columns`.
pub(crate) fn anchors(columns: &[usize], entries: &[Entry], order: &Order) -> Anchors {
    let ticker = Ticker::new();
    let mut all: Vec<(Anchor, Values)> = Vec::new();
    for entry in entries {
        ticker.tick();
        all.extend(anchors_of(columns, entry).map(|a| (a, entry.1.clone())));
    }
    cancel::stable_sort_by(&mut all, |a, b| anchor_order(order, &a.0, &b.0));
    PMap::from_sorted(all)
}

/// Follows the rows that a stage goes on from.
pub(crate) fn move_anchors(
    anchors: &mut Anchors,
    columns: &[usize],
    delta: &Delta,
    order: &Order,
    copies: &mut u64,
) -> Res<()> {
    let ticker = Ticker::new();
    let cmp = |a: &Anchor, b: &Anchor| anchor_order(order, a, b);
    for entry in &delta.lost {
        ticker.tick();
        for a in anchors_of(columns, entry) {
            anchors.remove(&a, &cmp, copies).ok_or_else(inconsistent)?;
        }
    }
    for entry in &delta.gained {
        ticker.tick();
        for a in anchors_of(columns, entry) {
            anchors.insert(a, entry.1.clone(), &cmp, copies);
        }
    }
    Ok(())
}

/// The rows that a stage goes on from and that an update left as they were.
pub(crate) struct Untouched<'i> {
    page: Page<'i>,
    /// Rows of the page that are no such ones.
    gained: HashSet<&'i MatchKey>,
    anchors: &'i Anchors,
}

impl<'i> Untouched<'i> {
    /// The rows of `page` without the `gained` ones; `anchors` are those of all of them.
    pub(crate) fn new(page: Page<'i>, gained: &'i [Entry], anchors: &'i Anchors) -> Self {
        Untouched {
            page,
            gained: gained.iter().map(|(at, _)| &at.at).collect(),
            anchors,
        }
    }

    /// Hands on the rows with the given nodes at the columns where one is given.
    pub(crate) fn each(
        &self,
        columns: &[Option<u32>],
        visit: &mut dyn FnMut(Arc<OutKey>, Values) -> Res<()>,
    ) -> Res<()> {
        let ticker = Ticker::new();
        let mut given = columns.iter().enumerate();
        let Some(place) = given.find_map(|(c, node)| node.map(|node| (c, node))) else {
            for (at, values) in self.page.rows() {
                ticker.tick();
                if !self.gained.contains(&at.at) && self.page.passes(values)? {
                    visit(Arc::new(at.clone()), values.clone())?;
                }
            }
            return Ok(());
        };
        let of = |a: &Anchor| (a.column, a.node);
        let start = self.anchors.partition_point(&|a| of(a) < place);
        for (a, values) in self.anchors.iter_from(start) {
            if of(a) != place {
                break;
            }
            ticker.tick();
            let mut fits = columns.iter().zip(values.iter());
            let fits =
                fits.all(|(node, v)| node.is_none_or(|n| matches!(v, V::Node(x) if *x == n)));
            if fits && !self.gained.contains(&a.at.at) {
                visit(a.at.clone(), values.clone())?;
            }
        }
        Ok(())
    }
}

/// A maintained structure lacks an entry it must have: a bug, reported so that the update
/// rebuilds instead of returning a wrong result.
fn inconsistent() -> Stop {
    Stop::Fail(crate::error::Error::Algorithm(
        "standing query: the maintained result lacks an entry it should hold".into(),
    ))
}
