//! Sparse LU factorization of a simplex basis, with Forrest–Tomlin updates and hypersparse solves.
//!
//! The basis is `B = L U`: `L` is a product of column etas, `U` is triangular in the order of the
//! pivots. Every pivot has a row, and the variable whose column has its pivot there is said to be
//! basic *in* that row. Rows and basis positions are thus one numbering, and no solve has to permute.
//!
//! **Factorization.** Columns and rows with a single entry left come first, because they cause no
//! fill-in: the unit columns of the logical variables and, in most programs, most of the others. The
//! rest is eliminated by Markowitz's rule: among a few of the shortest columns and rows, the pivot
//! with the smallest `(r - 1)(c - 1)`, for `f64` only pivots of at least a tenth of the largest entry
//! of their column, for rationals the shortest number among equals. Every choice is a function of the
//! input, so factorizations are deterministic.
//!
//! **Updates.** The column that enters the basis becomes the last one of `U`, and a row eta
//! eliminates what is left of its pivot row (Forrest and Tomlin 1972). The column (the *spike*) and
//! the multipliers of the eta are intermediate results of the two solves that a pivot of the simplex
//! method needs anyway.
//!
//! **Solves.** A right-hand side with few entries usually has a solution with few entries. A search
//! through the graph of `L` or `U` finds the positions that can become nonzero, in an order in which
//! they can be computed, and nothing else is touched (Gilbert and Peierls 1988). When it finds too
//! many, a pass over all pivots takes its place.

use super::num::Field;
use crate::cancel::Ticker;

pub(crate) const NONE: u32 = u32::MAX;

/// A vector with the list of the positions that may be nonzero, each once.
#[derive(Clone, Debug, Default)]
pub(crate) struct SparseVec<T> {
    pub(crate) val: Vec<T>,
    pub(crate) idx: Vec<u32>,
}

impl<T: Field> SparseVec<T> {
    pub(crate) fn new(len: usize) -> Self {
        SparseVec {
            val: vec![T::zero(); len],
            idx: Vec::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        for &i in &self.idx {
            self.val[i as usize] = T::zero();
        }
        self.idx.clear();
    }

    /// Sets position `i`, which is not listed yet.
    pub(crate) fn insert(&mut self, i: u32, value: T) {
        self.val[i as usize] = value;
        self.idx.push(i);
    }

    /// The listed positions with their values.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, &T)> {
        self.idx
            .iter()
            .map(|&i| (i as usize, &self.val[i as usize]))
    }

    /// Makes the list from the values, after a pass that did not keep it.
    fn collect(&mut self) {
        self.idx.clear();
        for (i, v) in (0u32..).zip(&mut self.val) {
            if !v.is_negligible() {
                self.idx.push(i);
            } else if !v.is_zero() {
                *v = T::zero();
            }
        }
    }
}

/// The room for a list that has outgrown its `len` entries. No list has 2^32 of them, but twice as many
/// as there are can be.
fn room_beyond(len: usize) -> u32 {
    (2 * len as u64 + 4).min(u32::MAX.into()) as u32
}

/// Lists of `(index, value)` entries that can grow, in one pool.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lists<T> {
    start: Vec<usize>,
    len: Vec<u32>,
    room: Vec<u32>,
    index: Vec<u32>,
    value: Vec<T>,
}

impl<T: Clone + Default> Lists<T> {
    /// Adds an empty list.
    pub(crate) fn add_list(&mut self) {
        self.start.push(self.index.len());
        self.len.push(0);
        self.room.push(0);
    }

    pub(crate) fn get(&self, list: usize) -> (&[u32], &[T]) {
        let range = self.start[list]..self.start[list] + self.len[list] as usize;
        (&self.index[range.clone()], &self.value[range])
    }

    fn indexes(&self, list: usize) -> &[u32] {
        self.get(list).0
    }

    pub(crate) fn len(&self, list: usize) -> usize {
        self.len[list] as usize
    }

    pub(crate) fn push(&mut self, list: usize, index: u32, value: T) {
        let len = self.len(list);
        if self.len[list] == self.room[list] {
            // Move the list to the end of the pool, where it gets more room.
            let (from, to) = (self.start[list], self.index.len());
            let room = room_beyond(len);
            self.index.resize(to + room as usize, 0);
            self.value.resize(to + room as usize, T::default());
            for k in 0..len {
                self.index[to + k] = self.index[from + k];
                self.value.swap(to + k, from + k);
            }
            self.start[list] = to;
            self.room[list] = room;
        }
        let at = self.start[list] + len;
        self.index[at] = index;
        self.value[at] = value;
        self.len[list] += 1;
    }

    /// Removes the entry at `position` of the list; the last one takes its place.
    fn remove(&mut self, list: usize, position: usize) -> T {
        self.len[list] -= 1;
        let (at, last) = (
            self.start[list] + position,
            self.start[list] + self.len(list),
        );
        self.index[at] = self.index[last];
        self.value.swap(at, last);
        std::mem::take(&mut self.value[last])
    }

    /// Removes the entry with `index`, if there is one.
    fn remove_index(&mut self, list: usize, index: u32) -> Option<T> {
        let position = self.indexes(list).iter().position(|&i| i == index)?;
        Some(self.remove(list, position))
    }

    /// Replaces everything by `lists` lists of the given `(list, index, value)` triples, each with
    /// room for `spare` more.
    pub(crate) fn fill(&mut self, lists: usize, triples: Vec<(u32, u32, T)>, spare: u32) {
        self.len.clear();
        self.len.resize(lists, 0);
        for (l, _, _) in &triples {
            self.len[*l as usize] += 1;
        }
        self.start.clear();
        self.room.clear();
        let mut end = 0;
        for len in &mut self.len {
            self.start.push(end);
            self.room.push(*len + spare);
            end += (*len + spare) as usize;
            *len = 0;
        }
        self.index.clear();
        self.index.resize(end, 0);
        self.value.clear();
        self.value.resize(end, T::default());
        for (l, i, v) in triples {
            let l = l as usize;
            let at = self.start[l] + self.len(l);
            self.index[at] = i;
            self.value[at] = v;
            self.len[l] += 1;
        }
    }
}

/// Finds what a triangular solve can reach.
#[derive(Clone, Debug, Default)]
struct Search {
    seen: Vec<bool>,
    stack: Vec<(u32, u32)>,
    /// The positions found, in reverse of an order in which they can be computed.
    found: Vec<u32>,
}

impl Search {
    /// The positions reachable from `seeds`, where `next` lists what a position contributes to;
    /// `false`, without a result, if that takes more than `budget` steps.
    fn run<'a>(
        &mut self,
        next: impl Fn(u32) -> &'a [u32],
        seeds: &[u32],
        mut budget: usize,
    ) -> bool {
        self.found.clear();
        let mut within = true;
        'seeds: for &seed in seeds {
            if std::mem::replace(&mut self.seen[seed as usize], true) {
                continue;
            }
            self.stack.push((seed, 0));
            while let Some((v, k)) = self.stack.last_mut() {
                let v = *v;
                let rest = &next(v)[*k as usize..];
                let step = rest.iter().position(|&w| !self.seen[w as usize]);
                let walked = step.map_or(rest.len(), |s| s + 1);
                *k += walked as u32;
                if budget <= walked {
                    within = false;
                    break 'seeds;
                }
                budget -= walked + 1;
                match step {
                    Some(s) => {
                        let w = rest[s];
                        self.seen[w as usize] = true;
                        self.stack.push((w, 0));
                    }
                    None => {
                        self.found.push(v);
                        self.stack.pop();
                    }
                }
            }
        }
        for (v, _) in self.stack.drain(..) {
            self.seen[v as usize] = false;
        }
        for &v in &self.found {
            self.seen[v as usize] = false;
        }
        within
    }
}

/// The triangular solves, for [`Factor::patience`].
#[derive(Clone, Copy)]
enum Solve {
    Lower,
    Upper,
    UpperTransposed,
    LowerTransposed,
}

/// So many solves go straight to the pass over all pivots after a search has found too much.
const PASSES_AFTER_FAILURE: u8 = 10;

/// The column of a basic variable.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Column<'a, T> {
    /// `-e_i`, of the logical variable of row `i`.
    Logical(u32),
    /// The rows and values of its entries.
    Structural(&'a [u32], &'a [T]),
}

/// The rows left without a pivot, and as many columns: the basis is singular.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Singular {
    pub(crate) rows: Vec<u32>,
    pub(crate) cols: Vec<u32>,
}

/// Entries of a vector.
pub(crate) type Entries<T> = Vec<(u32, T)>;

/// `B = L U` with its updates (see the module documentation).
#[derive(Clone, Debug, Default)]
pub(crate) struct Factor<T> {
    m: usize,
    /// The column etas of `L`, `b[i] -= l * b[r]`: per pivot row `r` the range of its entries, and
    /// the rows that have any in the order of the pivots.
    lower_range: Vec<(usize, usize)>,
    lower_order: Vec<u32>,
    lower_index: Vec<u32>,
    lower_value: Vec<T>,
    /// The same entries as `(r, l)` by the row `i` that they change, and the rows that have any in
    /// reverse order of the pivots.
    lower_t: Lists<T>,
    lower_t_order: Vec<u32>,
    /// The row etas of the updates, `b[r] -= Σ v * b[j]`.
    eta_row: Vec<u32>,
    eta_end: Vec<usize>,
    eta_index: Vec<u32>,
    eta_value: Vec<T>,
    /// `U`: the inverses of its diagonal, and the other entries by column as `(row, u)` and by row as `(column, u)`.
    inverse: Vec<T>,
    upper: Lists<T>,
    upper_t: Lists<T>,
    /// The pivots in order, with [`NONE`] in place of one that an update has moved to the end.
    order: Vec<u32>,
    place: Vec<u32>,
    /// Entries of the factorization, and those that the updates have added.
    entries: usize,
    added: usize,
    search: Search,
    patience: [u8; 4],
}

impl<T: Field> Factor<T> {
    /// The factorization of the basis of logical variables, `B = -I`.
    pub(crate) fn new(m: usize) -> Self {
        let mut f = Factor::default();
        for _ in 0..m {
            f.add_row();
        }
        f
    }

    /// Adds a row in which its own logical variable is basic and no other basic one has an entry.
    pub(crate) fn add_row(&mut self) {
        self.lower_range.push((0, 0));
        self.lower_t.add_list();
        self.inverse.push(T::one().neg());
        self.upper.add_list();
        self.upper_t.add_list();
        self.place.push(self.order.len() as u32);
        self.order.push(self.m as u32);
        self.search.seen.push(false);
        self.m += 1;
    }

    /// Whether so many updates have come together that a new factorization pays.
    pub(crate) fn is_worn(&self) -> bool {
        self.eta_row.len() >= 100 || self.added > self.entries + self.m
    }

    /// Number of updates since the factorization.
    pub(crate) fn updates(&self) -> usize {
        self.eta_row.len()
    }

    /// Whether to look for what `seeds` positions reach.
    fn tries_search(&mut self, solve: Solve, seeds: usize) -> bool {
        let patience = &mut self.patience[solve as usize];
        if *patience > 0 {
            *patience -= 1;
            return false;
        }
        16 * seeds <= self.m
    }

    fn budget(&self) -> usize {
        self.m / 4 + 16
    }

    /// Solves `B x = b` in place. `spike`, if given, receives `U x`, which [`Factor::update`] needs
    /// when `b` is the column that enters the basis.
    pub(crate) fn ftran(&mut self, b: &mut SparseVec<T>, spike: Option<&mut Entries<T>>) {
        // Whether `b.idx` lists every position that may be nonzero, some perhaps twice.
        let mut listed = true;
        let budget = self.budget();
        if !self.lower_order.is_empty() {
            listed = self.tries_search(Solve::Lower, b.idx.len());
            let (index, value) = (&self.lower_index, &self.lower_value);
            let range = |r: u32| {
                let (from, to) = self.lower_range[r as usize];
                from..to
            };
            let step = |b: &mut SparseVec<T>, r: u32| {
                let x = b.val[r as usize].clone();
                if !x.is_zero() {
                    for (&i, l) in index[range(r)].iter().zip(&value[range(r)]) {
                        b.val[i as usize].sub_mul(l, &x);
                    }
                }
            };
            if listed && !self.search.run(|r| &index[range(r)], &b.idx, budget) {
                self.patience[Solve::Lower as usize] = PASSES_AFTER_FAILURE;
                listed = false;
            }
            if listed {
                b.idx.clear();
                b.idx.extend(self.search.found.iter().rev());
                for k in 0..b.idx.len() {
                    step(b, b.idx[k]);
                }
            } else {
                for &r in &self.lower_order {
                    step(b, r);
                }
            }
        }
        let mut from = 0;
        for (&r, &to) in self.eta_row.iter().zip(&self.eta_end) {
            let mut x = std::mem::take(&mut b.val[r as usize]);
            let was_zero = x.is_zero();
            for (&j, v) in self.eta_index[from..to]
                .iter()
                .zip(&self.eta_value[from..to])
            {
                let y = &b.val[j as usize];
                if !y.is_zero() {
                    x.sub_mul(v, y);
                }
            }
            if listed && was_zero && !x.is_zero() {
                b.idx.push(r);
            }
            b.val[r as usize] = x;
            from = to;
        }
        if let Some(spike) = spike {
            self.copy_entries(b, listed, spike);
        }
        if listed && self.tries_search(Solve::Upper, b.idx.len()) {
            if self
                .search
                .run(|r| self.upper.indexes(r as usize), &b.idx, budget)
            {
                b.idx.clear();
                b.idx.extend(self.search.found.iter().rev());
                for k in 0..b.idx.len() {
                    triangular_step(&self.inverse, &self.upper, b, b.idx[k]);
                }
                return;
            }
            self.patience[Solve::Upper as usize] = PASSES_AFTER_FAILURE;
        }
        for &r in self.order.iter().rev() {
            if r != NONE {
                triangular_step(&self.inverse, &self.upper, b, r);
            }
        }
        b.collect();
    }

    /// Copies the nonzero entries of `b`, whose list is complete if `listed` but may repeat itself.
    fn copy_entries(&mut self, b: &SparseVec<T>, listed: bool, out: &mut Entries<T>) {
        out.clear();
        if !listed {
            for (i, v) in (0u32..).zip(&b.val) {
                if !v.is_zero() {
                    out.push((i, v.clone()));
                }
            }
            return;
        }
        for &i in &b.idx {
            let v = &b.val[i as usize];
            if !v.is_zero() && !std::mem::replace(&mut self.search.seen[i as usize], true) {
                out.push((i, v.clone()));
            }
        }
        for (i, _) in out.iter() {
            self.search.seen[*i as usize] = false;
        }
    }

    /// Solves `y B = c` in place. `partial`, if given, receives the solution of `z U = c`, which
    /// [`Factor::update`] needs when `c` is the unit vector of the row that the pivot is in.
    pub(crate) fn btran(&mut self, c: &mut SparseVec<T>, partial: Option<&mut Entries<T>>) {
        let budget = self.budget();
        let mut listed = self.tries_search(Solve::UpperTransposed, c.idx.len());
        if listed
            && !self
                .search
                .run(|r| self.upper_t.indexes(r as usize), &c.idx, budget)
        {
            self.patience[Solve::UpperTransposed as usize] = PASSES_AFTER_FAILURE;
            listed = false;
        }
        if listed {
            c.idx.clear();
            c.idx.extend(self.search.found.iter().rev());
            for k in 0..c.idx.len() {
                triangular_step(&self.inverse, &self.upper_t, c, c.idx[k]);
            }
        } else {
            for &r in &self.order {
                if r != NONE {
                    triangular_step(&self.inverse, &self.upper_t, c, r);
                }
            }
        }
        if let Some(partial) = partial {
            self.copy_entries(c, listed, partial);
        }
        for k in (0..self.eta_row.len()).rev() {
            let y = c.val[self.eta_row[k] as usize].clone();
            if y.is_zero() {
                continue;
            }
            let from = if k > 0 { self.eta_end[k - 1] } else { 0 };
            let range = from..self.eta_end[k];
            for (&j, v) in self.eta_index[range.clone()]
                .iter()
                .zip(&self.eta_value[range])
            {
                let x = &mut c.val[j as usize];
                if listed && x.is_zero() {
                    c.idx.push(j);
                }
                x.sub_mul(v, &y);
            }
        }
        let step = |c: &mut SparseVec<T>, r: u32| {
            let y = c.val[r as usize].clone();
            if !y.is_zero() {
                let (index, value) = self.lower_t.get(r as usize);
                for (&p, l) in index.iter().zip(value) {
                    c.val[p as usize].sub_mul(l, &y);
                }
            }
        };
        // The search also takes positions out of the list that the etas have repeated.
        if listed && self.patience[Solve::LowerTransposed as usize] == 0 {
            if self
                .search
                .run(|r| self.lower_t.indexes(r as usize), &c.idx, budget)
            {
                c.idx.clear();
                c.idx.extend(self.search.found.iter().rev());
                for k in 0..c.idx.len() {
                    step(c, c.idx[k]);
                }
                return;
            }
            self.patience[Solve::LowerTransposed as usize] = PASSES_AFTER_FAILURE;
        } else {
            let patience = &mut self.patience[Solve::LowerTransposed as usize];
            *patience = patience.saturating_sub(1);
        }
        for &r in &self.lower_t_order {
            step(c, r);
        }
        c.collect();
    }

    /// Replaces the column that is basic in row `r` by a column `a`, given entry `r` of `B⁻¹ a`, the
    /// spike of `ftran(a)` and the partial result of `btran(e_r)`.
    pub(crate) fn update(&mut self, r: usize, alpha: &T, spike: &Entries<T>, partial: &Entries<T>) {
        // The pivot becomes alpha times what it was.
        let old = self.inverse[r].inverse();
        self.inverse[r] = self.inverse[r].mul(&alpha.inverse());
        // The old column leaves both copies of U, and so does the old row.
        take_out(&mut self.upper, &mut self.upper_t, r);
        take_out(&mut self.upper_t, &mut self.upper, r);
        for (i, v) in spike {
            if *i as usize != r {
                self.upper.push(r, *i, v.clone());
                self.upper_t.push(*i as usize, r as u32, v.clone());
            }
        }
        // Σ v u_j over the later rows j is what row r has beside its diagonal for v = -z_j / z_r, and
        // z_r is 1 / old.
        for (j, z) in partial {
            if *j as usize != r {
                self.eta_index.push(*j);
                self.eta_value.push(z.mul(&old).neg());
            }
        }
        self.added += spike.len() + partial.len();
        self.eta_row.push(r as u32);
        self.eta_end.push(self.eta_index.len());
        self.order[self.place[r] as usize] = NONE;
        self.place[r] = self.order.len() as u32;
        self.order.push(r as u32);
    }

    /// Factors the basis whose columns are given, `m` of them, and returns the row in which each is
    /// basic.
    pub(crate) fn factorize(&mut self, cols: &[Column<'_, T>]) -> Result<Vec<u32>, Singular> {
        let m = self.m;
        debug_assert_eq!(cols.len(), m);
        self.lower_range.fill((0, 0));
        self.lower_order.clear();
        self.lower_index.clear();
        self.lower_value.clear();
        self.eta_row.clear();
        self.eta_end.clear();
        self.eta_index.clear();
        self.eta_value.clear();
        self.order.clear();
        self.added = 0;
        self.patience = [0; 4];
        let mut e = Elimination::new(self, cols);
        e.peel(cols);
        e.eliminate_rest(cols);
        let (row_of, triples) = (e.row_of, e.upper);
        if self.order.len() < m {
            let mut pivotal = vec![false; m];
            self.order.iter().for_each(|&r| pivotal[r as usize] = true);
            return Err(Singular {
                rows: (0..m as u32).filter(|&r| !pivotal[r as usize]).collect(),
                cols: (0..m as u32)
                    .filter(|&c| row_of[c as usize] == NONE)
                    .collect(),
            });
        }
        for (k, &r) in (0u32..).zip(&self.order) {
            self.place[r as usize] = k;
        }
        self.entries = triples.len() + self.lower_index.len();
        // Room for the columns that updates replace: every later one adds an entry to some rows.
        let by_column = triples
            .iter()
            .map(|(r, c, u)| (row_of[*c as usize], *r, u.clone()))
            .collect();
        self.upper.fill(m, by_column, 0);
        let by_row = triples
            .into_iter()
            .map(|(r, c, u)| (r, row_of[c as usize], u))
            .collect();
        self.upper_t.fill(m, by_row, 4);
        let mut by_changed_row = Vec::with_capacity(self.lower_index.len());
        for &r in &self.lower_order {
            let (from, to) = self.lower_range[r as usize];
            for e in from..to {
                by_changed_row.push((self.lower_index[e], r, self.lower_value[e].clone()));
            }
        }
        self.lower_t.fill(m, by_changed_row, 0);
        self.lower_t_order.clear();
        for &r in self.order.iter().rev() {
            if self.lower_t.len(r as usize) > 0 {
                self.lower_t_order.push(r);
            }
        }
        Ok(row_of)
    }

    /// Adds the column eta of pivot row `r`.
    fn push_lower(&mut self, r: u32, entries: impl Iterator<Item = (u32, T)>) {
        let from = self.lower_index.len();
        for (i, l) in entries {
            self.lower_index.push(i);
            self.lower_value.push(l);
        }
        let to = self.lower_index.len();
        if to > from {
            self.lower_range[r as usize] = (from, to);
            self.lower_order.push(r);
        }
    }
}

/// Empties list `r` of one copy of a matrix and removes its entries from the lists of the other.
fn take_out<T: Field>(lists: &mut Lists<T>, transposed: &mut Lists<T>, r: usize) {
    while let Some(&i) = lists.indexes(r).last() {
        lists.remove(r, lists.len(r) - 1);
        transposed.remove_index(i as usize, r as u32);
    }
}

/// Computes `x_r` of a solve with `U` or its transpose and takes its share from the others.
fn triangular_step<T: Field>(inverse: &[T], lists: &Lists<T>, b: &mut SparseVec<T>, r: u32) {
    let r = r as usize;
    if b.val[r].is_negligible() {
        b.val[r] = T::zero();
        return;
    }
    let x = b.val[r].mul(&inverse[r]);
    let (index, value) = lists.get(r);
    for (&i, u) in index.iter().zip(value) {
        b.val[i as usize].sub_mul(u, &x);
    }
    b.val[r] = x;
}

/// Items by the number of entries they have left, as doubly linked lists.
struct ByCount {
    first: Vec<u32>,
    next: Vec<u32>,
    previous: Vec<u32>,
}

impl ByCount {
    fn new(items: usize) -> Self {
        ByCount {
            first: vec![NONE; items + 1],
            next: vec![NONE; items],
            previous: vec![NONE; items],
        }
    }

    fn link(&mut self, item: u32, count: usize) {
        let head = std::mem::replace(&mut self.first[count], item);
        self.next[item as usize] = head;
        self.previous[item as usize] = NONE;
        if head != NONE {
            self.previous[head as usize] = item;
        }
    }

    fn unlink(&mut self, item: u32, count: usize) {
        let (next, previous) = (self.next[item as usize], self.previous[item as usize]);
        if previous == NONE {
            self.first[count] = next;
        } else {
            self.next[previous as usize] = next;
        }
        if next != NONE {
            self.previous[next as usize] = previous;
        }
    }

    fn with_count(&self, count: usize) -> impl Iterator<Item = u32> {
        let mut item = self.first[count];
        std::iter::from_fn(move || {
            let found = (item != NONE).then_some(item)?;
            item = self.next[found as usize];
            Some(found)
        })
    }
}

/// So many columns and rows are looked at for a pivot that causes less fill-in.
const CANDIDATES: usize = 4;

/// The least size of a pivot relative to the largest entry of its column (`f64` only).
const THRESHOLD: f64 = 0.1;

/// The state of a factorization: what has no pivot yet is *active*.
struct Elimination<'f, T> {
    f: &'f mut Factor<T>,
    /// The row that each column has its pivot in, or [`NONE`].
    row_of: Vec<u32>,
    pivotal: Vec<bool>,
    /// The off-diagonal entries of `U` as `(row, column of the basis, value)`.
    upper: Vec<(u32, u32, T)>,
    /// Active entries per column and row.
    col_count: Vec<u32>,
    row_count: Vec<u32>,
}

impl<'f, T: Field> Elimination<'f, T> {
    fn new(f: &'f mut Factor<T>, cols: &[Column<'_, T>]) -> Self {
        let m = f.m;
        let mut e = Elimination {
            f,
            row_of: vec![NONE; m],
            pivotal: vec![false; m],
            upper: Vec::new(),
            col_count: vec![0; m],
            row_count: vec![0; m],
        };
        for (c, col) in (0u32..).zip(cols) {
            if let Column::Logical(r) = *col
                && !e.pivotal[r as usize]
            {
                e.pivot(r, c, T::one().neg());
            }
        }
        e
    }

    fn pivot(&mut self, r: u32, c: u32, inverse: T) {
        self.row_of[c as usize] = r;
        self.pivotal[r as usize] = true;
        self.f.inverse[r as usize] = inverse;
        self.f.order.push(r);
    }

    /// Eliminates columns and rows with a single active entry as long as there are any.
    fn peel(&mut self, cols: &[Column<'_, T>]) {
        let m = self.f.m;
        // The structural columns by row, as positions in their column.
        let mut start = vec![0u32; m + 1];
        for (c, col) in cols.iter().enumerate() {
            let Column::Structural(rows, values) = *col else {
                continue;
            };
            for (&r, v) in rows.iter().zip(values) {
                if v.is_zero() {
                    continue;
                }
                start[r as usize + 1] += 1;
                if self.pivotal[r as usize] {
                    self.upper.push((r, c as u32, v.clone()));
                } else {
                    self.col_count[c] += 1;
                    self.row_count[r as usize] += 1;
                }
            }
        }
        for r in 0..m {
            start[r + 1] += start[r];
        }
        let mut entries = vec![(0u32, 0u32); start[m] as usize];
        let mut end = start.clone();
        for (c, col) in (0u32..).zip(cols) {
            let Column::Structural(rows, values) = *col else {
                continue;
            };
            for ((&r, v), k) in rows.iter().zip(values).zip(0u32..) {
                if !v.is_zero() {
                    let at = &mut end[r as usize];
                    entries[*at as usize] = (c, k);
                    *at += 1;
                }
            }
        }
        let by_row = |r: u32| {
            let r = r as usize;
            &entries[start[r] as usize..start[r + 1] as usize]
        };
        let structural = |c: u32| match cols[c as usize] {
            Column::Structural(rows, values) => (rows, values),
            Column::Logical(_) => (&[][..], &[][..]),
        };
        let mut short_cols: Vec<u32> = (0..m as u32)
            .rev()
            .filter(|&c| self.col_count[c as usize] == 1)
            .collect();
        let mut short_rows: Vec<u32> = (0..m as u32)
            .rev()
            .filter(|&r| self.row_count[r as usize] == 1)
            .collect();
        loop {
            if let Some(c) = short_cols.pop() {
                if self.row_of[c as usize] != NONE || self.col_count[c as usize] != 1 {
                    continue;
                }
                let (rows, values) = structural(c);
                let (&r, value) = rows
                    .iter()
                    .zip(values)
                    .find(|(r, v)| !self.pivotal[**r as usize] && !v.is_zero())
                    .expect("an active entry for the count");
                self.pivot(r, c, value.inverse());
                for &(other, k) in by_row(r) {
                    if self.row_of[other as usize] != NONE {
                        continue;
                    }
                    let value = structural(other).1[k as usize].clone();
                    self.upper.push((r, other, value));
                    self.col_count[other as usize] -= 1;
                    if self.col_count[other as usize] == 1 {
                        short_cols.push(other);
                    }
                }
            } else if let Some(r) = short_rows.pop() {
                if self.pivotal[r as usize] || self.row_count[r as usize] != 1 {
                    continue;
                }
                let &(c, k) = by_row(r)
                    .iter()
                    .find(|(c, _)| self.row_of[*c as usize] == NONE)
                    .expect("an active entry for the count");
                let (rows, values) = structural(c);
                let inverse = values[k as usize].inverse();
                self.pivot(r, c, inverse.clone());
                let mut eta = Vec::new();
                for (&i, v) in rows.iter().zip(values) {
                    if self.pivotal[i as usize] || v.is_zero() {
                        continue;
                    }
                    eta.push((i, v.mul(&inverse)));
                    self.row_count[i as usize] -= 1;
                    if self.row_count[i as usize] == 1 {
                        short_rows.push(i);
                    }
                }
                self.f.push_lower(r, eta.into_iter());
            } else {
                break;
            }
            // No other counts change: the pivot column of the first case has no other active row, and
            // the pivot row of the second one no other active column.
        }
    }

    /// Eliminates what [`Elimination::peel`] left, by Markowitz's rule.
    fn eliminate_rest(&mut self, cols: &[Column<'_, T>]) {
        let m = self.f.m;
        let mut triples = Vec::new();
        for (c, col) in (0u32..).zip(cols) {
            if self.row_of[c as usize] != NONE {
                continue;
            }
            if let Column::Structural(rows, values) = *col {
                for (&r, v) in rows.iter().zip(values) {
                    if !self.pivotal[r as usize] && !v.is_zero() {
                        triples.push((c, r, v.clone()));
                    }
                }
            }
        }
        if triples.is_empty() {
            return;
        }
        // The active part: values by column, the pattern alone by row.
        let mut rows = Lists::<()>::default();
        rows.fill(m, triples.iter().map(|(c, r, _)| (*r, *c, ())).collect(), 2);
        let mut active = Lists::default();
        active.fill(m, triples, 2);
        let (mut cols_by, mut rows_by) = (ByCount::new(m), ByCount::new(m));
        for i in (0..m).rev() {
            if active.len(i) > 0 {
                cols_by.link(i as u32, active.len(i));
            }
            if rows.len(i) > 0 {
                rows_by.link(i as u32, rows.len(i));
            }
        }
        // Where a row is in the current eta, and the last column in which it was found there.
        let mut in_eta = vec![NONE; m];
        let mut met = vec![NONE; m];
        let ticker = Ticker::new();
        while let Some((r, c)) = find_pivot(&active, &rows, &cols_by, &rows_by) {
            ticker.tick();
            cols_by.unlink(c, active.len(c as usize));
            rows_by.unlink(r, rows.len(r as usize));
            let inverse = active
                .remove_index(c as usize, r)
                .expect("the pivot is an entry")
                .inverse();
            let mut eta: Entries<T> = Vec::with_capacity(active.len(c as usize));
            while active.len(c as usize) > 0 {
                let i = active.indexes(c as usize)[0];
                let l = active.remove(c as usize, 0).mul(&inverse);
                rows_by.unlink(i, rows.len(i as usize));
                rows.remove_index(i as usize, c);
                in_eta[i as usize] = eta.len() as u32;
                eta.push((i, l));
            }
            while rows.len(r as usize) > 0 {
                let other = rows.indexes(r as usize)[0];
                rows.remove(r as usize, 0);
                if other == c {
                    continue;
                }
                let o = other as usize;
                ticker.tick_by(active.len(o) + eta.len());
                cols_by.unlink(other, active.len(o));
                let u = active
                    .remove_index(o, r)
                    .expect("the pattern has the entry");
                let mut k = 0;
                let mut hits = 0;
                while k < active.len(o) {
                    let i = active.indexes(o)[k] as usize;
                    if in_eta[i] != NONE {
                        hits += 1;
                        met[i] = other;
                        let at = active.start[o] + k;
                        active.value[at].sub_mul(&eta[in_eta[i] as usize].1, &u);
                        if active.value[at].is_negligible() {
                            active.remove(o, k);
                            rows.remove_index(i, other);
                            continue;
                        }
                    }
                    k += 1;
                }
                if hits < eta.len() {
                    for (i, l) in &eta {
                        if met[*i as usize] != other {
                            let mut v = T::zero();
                            v.sub_mul(l, &u);
                            if !v.is_negligible() {
                                active.push(o, *i, v);
                                rows.push(*i as usize, other, ());
                            }
                        }
                    }
                }
                self.upper.push((r, other, u));
                if active.len(o) > 0 {
                    cols_by.link(other, active.len(o));
                }
            }
            for (i, _) in &eta {
                let i = *i as usize;
                in_eta[i] = NONE;
                met[i] = NONE;
                if rows.len(i) > 0 {
                    rows_by.link(i as u32, rows.len(i));
                }
            }
            self.pivot(r, c, inverse);
            self.f.push_lower(r, eta.into_iter());
        }
    }
}

/// The pivot `(row, column)` for the least fill-in among a few candidates, `None` if no entry is left.
fn find_pivot<T: Field>(
    active: &Lists<T>,
    rows: &Lists<()>,
    cols_by: &ByCount,
    rows_by: &ByCount,
) -> Option<(u32, u32)> {
    // Markowitz's cost, the size of the number, and the pivot.
    let mut best: Option<(usize, u64, u32, u32)> = None;
    let mut tried = 0;
    let least = |values: &[T]| THRESHOLD * values.iter().map(T::magnitude).fold(0.0, f64::max);
    for count in 1..cols_by.first.len() {
        let enough = |best: &Option<(usize, u64, u32, u32)>, tried: usize| {
            best.is_some_and(|b| tried >= CANDIDATES || b.0 <= (count - 1) * (count - 1))
        };
        if enough(&best, tried) {
            break;
        }
        for c in cols_by.with_count(count) {
            let (index, value) = active.get(c as usize);
            let least = least(value);
            for (&r, v) in index.iter().zip(value) {
                if v.magnitude() >= least {
                    let cost = (rows.len(r as usize) - 1) * (count - 1);
                    let key = (cost, v.length(), c, r);
                    if best.is_none_or(|b| key < b) {
                        best = Some(key);
                    }
                }
            }
            tried += 1;
            if enough(&best, tried) {
                break;
            }
        }
        if enough(&best, tried) {
            break;
        }
        for r in rows_by.with_count(count) {
            for &c in rows.indexes(r as usize) {
                let cost = (active.len(c as usize) - 1) * (count - 1);
                if best.is_some_and(|b| cost > b.0) {
                    continue;
                }
                let (index, value) = active.get(c as usize);
                let at = index
                    .iter()
                    .position(|&i| i == r)
                    .expect("the pattern has the entry");
                if value[at].magnitude() >= least(value) {
                    let key = (cost, value[at].length(), c, r);
                    if best.is_none_or(|b| key < b) {
                        best = Some(key);
                    }
                }
            }
            tried += 1;
            if enough(&best, tried) {
                break;
            }
        }
    }
    best.map(|(_, _, c, r)| (r, c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algorithms::rng::Rng;
    use crate::lp::num::Num;
    use crate::rational::Rational;

    type Matrix<T> = Vec<(Vec<u32>, Vec<T>)>;

    #[test]
    fn the_room_of_a_list_stays_in_range() {
        assert_eq!([0, 1, 10].map(room_beyond), [4, 6, 24]);
        let half = 1 << 31;
        assert_eq!(room_beyond(half - 3), u32::MAX - 1);
        assert_eq!(room_beyond(half - 2), u32::MAX);
        assert_eq!(room_beyond(half), u32::MAX);
    }

    fn columns<T>(cols: &Matrix<T>) -> Vec<Column<'_, T>> {
        cols.iter()
            .map(|(rows, values)| Column::Structural(rows, values))
            .collect()
    }

    fn number<T: Field>(v: i64) -> T {
        let mut out = T::zero();
        for _ in 0..v.abs() {
            out = if v > 0 {
                out.add(&T::one())
            } else {
                out.sub(&T::one())
            };
        }
        out
    }

    /// A random vector with `entries` nonzero entries.
    fn vector<T: Field>(rng: &mut Rng, m: usize, entries: usize) -> SparseVec<T> {
        let mut v = SparseVec::new(m);
        for i in rng.sample(m, entries) {
            v.insert(i as u32, number(1 + rng.below(9) as i64));
        }
        v
    }

    /// `B x`, where `x[r]` belongs to the column that is basic in row `r`.
    fn product<T: Field>(cols: &Matrix<T>, col_in: &[usize], x: &[T]) -> Vec<T> {
        let mut out = vec![T::zero(); x.len()];
        for (r, x) in x.iter().enumerate() {
            let (rows, values) = &cols[col_in[r]];
            for (&i, v) in rows.iter().zip(values) {
                out[i as usize].add_mul(v, x);
            }
        }
        out
    }

    fn check_list<T: Field>(x: &SparseVec<T>) {
        let mut listed = vec![0; x.val.len()];
        x.idx.iter().for_each(|&i| listed[i as usize] += 1);
        for (v, &times) in x.val.iter().zip(&listed) {
            assert!(times <= 1 && (times == 1 || v.is_zero()));
        }
    }

    /// Factors random sparse matrices, solves with them, replaces columns, and compares every
    /// result with a product. `m` is large enough for searches and passes over all pivots both.
    fn solves_and_updates<T: Num>(seed: u64, near: impl Fn(&T, &T) -> bool) -> [usize; 2] {
        let mut rng = Rng::new(seed);
        let mut searched = [0; 2];
        for trial in 0..24 {
            let m = [1, 2, 7, 40, 150, 400][trial % 6];
            let dense = trial % 4;
            // A permuted diagonal, and up to `dense` more entries per column.
            let mut diagonal: Vec<usize> = (0..m).collect();
            rng.shuffle(&mut diagonal);
            let column = |rng: &mut Rng, c: usize| {
                let mut rows = vec![diagonal[c] as u32];
                let mut values = vec![number::<T>(5 + rng.below(5) as i64)];
                for _ in 0..rng.below(dense as u64 + 1) {
                    let r = rng.below(m as u64) as u32;
                    if !rows.contains(&r) {
                        rows.push(r);
                        values.push(number([-2, -1, 1, 2][rng.below(4) as usize]));
                    }
                }
                (rows, values)
            };
            let mut cols: Matrix<T> = (0..m).map(|c| column(&mut rng, c)).collect();
            let mut f = Factor::new(m);
            let mut col_in = vec![usize::MAX; m];
            let factor = |f: &mut Factor<T>, cols: &Matrix<T>, col_in: &mut Vec<usize>| {
                let Ok(row_of) = f.factorize(&columns(cols)) else {
                    return false;
                };
                for (c, &r) in row_of.iter().enumerate() {
                    col_in[r as usize] = c;
                }
                true
            };
            if !factor(&mut f, &cols, &mut col_in) {
                continue; // a random matrix can be singular
            }
            for round in 0..40 {
                let entries = [1, 2, m / 2, m][round % 4].min(m);
                let b: SparseVec<T> = vector(&mut rng, m, entries);
                let mut x = b.clone();
                f.ftran(&mut x, None);
                check_list(&x);
                searched[usize::from(16 * x.idx.len() < m)] += 1;
                for (got, want) in product(&cols, &col_in, &x.val).iter().zip(&b.val) {
                    assert!(
                        near(got, want),
                        "trial {trial} round {round}: {got:?} {want:?}"
                    );
                }
                let mut y = b.clone();
                f.btran(&mut y, None);
                check_list(&y);
                for (r, want) in b.val.iter().enumerate() {
                    let mut got = T::zero();
                    let (rows, values) = &cols[col_in[r]];
                    for (&i, v) in rows.iter().zip(values) {
                        got.add_mul(v, &y.val[i as usize]);
                    }
                    assert!(
                        near(&got, want),
                        "trial {trial} round {round}: {got:?} {want:?}"
                    );
                }
                // Another column takes the place of the one that is basic in a row.
                let r = rng.below(m as u64) as usize;
                let c = col_in[r];
                let new = column(&mut rng, c);
                let mut alpha = SparseVec::new(m);
                for (&i, v) in new.0.iter().zip(&new.1) {
                    alpha.insert(i, v.clone());
                }
                let (mut spike, mut partial) = (Vec::new(), Vec::new());
                f.ftran(&mut alpha, Some(&mut spike));
                if alpha.val[r].approx().abs() < 1e-3 {
                    continue;
                }
                let mut unit = SparseVec::new(m);
                unit.insert(r as u32, T::one());
                f.btran(&mut unit, Some(&mut partial));
                f.update(r, &alpha.val[r], &spike, &partial);
                cols[c] = new;
                if round % 16 == 15 {
                    assert!(factor(&mut f, &cols, &mut col_in));
                }
            }
        }
        searched
    }

    #[test]
    fn solves_match_products_through_updates() {
        let exact = solves_and_updates::<Rational>(11, |a, b| a == b);
        let float = solves_and_updates::<f64>(12, |a, b| (a - b).abs() < 1e-6 * (1.0 + b.abs()));
        // Both kinds of solves have run: with a short list of what can be nonzero, and without.
        for [passes, searches] in [exact, float] {
            assert!(passes > 100 && searches > 100, "{passes} {searches}");
        }
    }

    #[test]
    fn logical_columns_and_new_rows() {
        let q = |v: i64| Rational::from(v);
        // Columns: the logical of row 1, then (2, 3, 0) and (0, 1, 4).
        let (rows, a, b) = ([0, 1], [q(2), q(3)], [q(1), q(4)]);
        let cols = [
            Column::Logical(1),
            Column::Structural(&rows, &a),
            Column::Structural(&[1, 2], &b),
        ];
        let mut f = Factor::new(3);
        assert_eq!(f.factorize(&cols), Ok(vec![1, 0, 2]));
        f.add_row();
        let mut x = SparseVec::new(4);
        for (i, v) in [(0, 6), (1, 5), (2, 8), (3, 7)] {
            x.insert(i, q(v));
        }
        f.ftran(&mut x, None);
        // 2 x0 = 6, 4 x2 = 8, -x1 + 3 x0 + x2 = 5, -x3 = 7
        assert_eq!(x.val, [q(3), q(6), q(2), q(-7)]);
    }

    #[test]
    fn reports_the_rows_and_columns_of_a_singular_basis() {
        let one = Rational::one;
        let cols: Matrix<Rational> = vec![
            (vec![0, 1], vec![one(), one()]),
            (vec![0, 1], vec![one(), one()]),
            (vec![2], vec![one()]),
        ];
        let e = Factor::new(3).factorize(&columns(&cols)).unwrap_err();
        assert_eq!((e.rows.len(), e.cols.len()), (1, 1));
        let twice = [Column::<f64>::Logical(1), Column::Logical(1)];
        let e = Factor::new(2).factorize(&twice).unwrap_err();
        assert_eq!((e.rows, e.cols), (vec![0], vec![1]));
    }
}
