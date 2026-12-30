//! Memory that an algorithm asks for. An allocation that fails ends the process, so what grows faster than
//! the graph is made by these functions: they return the vector for which they have asked, or
//! `LimitExceeded`. What was only looked at could be taken by another thread before it is used.
//!
//! [`check`] does no more than look. It is for the sum of many parts, before the first of them is made: a
//! system that promises more than it has refuses only what is too much at once.

use std::fmt::{Arguments, Display};
use std::sync::Arc;

use super::frozen::Frozen;
use super::to_ids;
use crate::cancel::{Large, poll_by};
use crate::error::{Error, Result};

#[cfg(test)]
thread_local! {
    /// The bytes that these functions take for all the memory there is.
    pub(super) static MEMORY: std::cell::Cell<u128> = const { std::cell::Cell::new(u128::MAX) };
    /// The bytes that [`check`] has looked for, and those of the vectors that [`room`] has returned.
    pub(super) static LOOKED_FOR: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
    pub(super) static RETURNED: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
}

fn refused(bytes: u128, what: impl Display) -> Error {
    Error::LimitExceeded(format!(
        "{what} takes {:.1} GB, more than there is memory for",
        bytes as f64 / 1e9
    ))
}

/// Whether a test leaves this much.
fn allowed(_bytes: u128) -> bool {
    #[cfg(test)]
    return _bytes <= MEMORY.get();
    #[cfg(not(test))]
    true
}

/// An empty vector with room for `len` items.
pub(super) fn room<T>(len: u128, what: impl Display) -> Result<Vec<T>> {
    let bytes = len.saturating_mul(size_of::<T>() as u128);
    let mut out = Vec::new();
    let fits =
        allowed(bytes) && usize::try_from(len).is_ok_and(|len| out.try_reserve_exact(len).is_ok());
    if !fits {
        return Err(refused(bytes, what));
    }
    #[cfg(test)]
    RETURNED.set(RETURNED.get() + bytes);
    Ok(out)
}

/// `len` times `value`.
pub(super) fn filled<T: Clone>(len: usize, value: T, what: impl Display) -> Result<Vec<T>> {
    let mut out = room(len as u128, what)?;
    out.resize(len, value);
    Ok(out)
}

/// Room for `more` items in a vector that grows.
pub(super) fn reserve<T>(list: &mut Vec<T>, more: usize, what: impl Display) -> Result<()> {
    let bytes = (list.len() as u128 + more as u128) * size_of::<T>() as u128;
    if allowed(bytes) && list.try_reserve(more).is_ok() {
        Ok(())
    } else {
        Err(refused(bytes, what))
    }
}

/// `LimitExceeded` unless there is memory for `more` bytes of something made of many parts that already
/// holds `held`.
pub(super) fn check(held: u128, more: u128, what: Arguments<'_>) -> Result<()> {
    let bytes = held.saturating_add(more);
    let fits = allowed(bytes)
        && usize::try_from(more).is_ok_and(|more| {
            let mut room: Vec<u8> = Vec::new();
            let fits = room.try_reserve_exact(more).is_ok();
            std::hint::black_box(room);
            fits
        });
    if !fits {
        return Err(refused(bytes, what));
    }
    #[cfg(test)]
    LOOKED_FOR.set(LOOKED_FOR.get() + more);
    Ok(())
}

/// [`check`] for a graph of so many nodes and edges, and `listed` bytes for each edge in the list from
/// which it is made.
pub(super) fn check_graph(nodes: usize, edges: u128, listed: usize) -> Result<()> {
    // Measured, rounded down: complete graphs, paths and random graphs take no less.
    const NODE: u128 = 256;
    const EDGE: u128 = 192;
    check(
        0,
        (nodes as u128 * NODE).saturating_add(edges.saturating_mul(EDGE + listed as u128)),
        format_args!("a graph of {nodes} nodes and {edges} edges"),
    )
}

/// [`check`] for all the dense matrices of `rows x columns` that an algorithm has at a time: `bytes` is
/// what a cell takes in all of them together.
pub(super) fn check_dense(rows: usize, columns: usize, bytes: usize) -> Result<()> {
    check(
        0,
        rows as u128 * columns as u128 * bytes as u128,
        format_args!("a dense matrix of {rows} x {columns}"),
    )
}

/// A row-major matrix full of `value`.
pub(super) fn dense<T: Clone>(rows: usize, columns: usize, value: T) -> Result<Vec<T>> {
    let mut out = room(
        rows as u128 * columns as u128,
        format_args!("a dense matrix of {rows} x {columns}"),
    )?;
    for row in 1..=rows {
        poll_by(1 + columns / 32);
        out.resize(row * columns, value.clone());
    }
    Ok(out)
}

/// [`dense`] with as many columns as rows.
pub(super) fn square<T: Clone>(n: usize, value: T) -> Result<Vec<T>> {
    dense(n, n, value)
}

/// [`dense`] with a vector for each row.
pub(super) fn dense_rows<T: Clone>(rows: usize, columns: usize, value: T) -> Result<Vec<Vec<T>>> {
    let mut out = room(
        rows as u128,
        format_args!("a dense matrix of {rows} x {columns}"),
    )?;
    for _ in 0..rows {
        out.push(dense(1, columns, value.clone())?);
    }
    Ok(out)
}

/// A result of lists whose number can grow exponentially with the graph and is known only when all of
/// them are found.
pub(super) struct Lists<T: Send + 'static> {
    pub(super) lists: Large<Vec<Vec<T>>>,
    /// What the lists are, in errors.
    what: &'static str,
    /// The bytes that are held.
    held: u128,
    /// The bytes that there was memory for when it was last asked for, less those taken since.
    room: u128,
}

impl<T: Send + 'static> Lists<T> {
    /// The memory asked for at a time: asking takes longer than to add a short list.
    const STEP: u128 = 1 << 20;

    pub(super) fn new(what: &'static str) -> Self {
        Lists {
            lists: Large::new(Vec::new()),
            what,
            held: 0,
            room: 0,
        }
    }

    /// `LimitExceeded` if there is no memory for `list` in addition to those before it.
    pub(super) fn push(&mut self, list: Vec<T>) -> Result<()> {
        let bytes = (size_of_val(&*list) + size_of::<Vec<T>>()) as u128;
        let (count, name) = (self.lists.len() + 1, self.what);
        if bytes > self.room {
            let more = bytes.max(Self::STEP);
            check(
                self.held,
                more,
                format_args!("a list of at least {count} {name}"),
            )?;
            self.room = more;
        }
        self.lists.try_reserve(1).map_err(|_| {
            refused(
                self.held + bytes,
                format_args!("a list of at least {count} {name}"),
            )
        })?;
        self.room -= bytes;
        self.held += bytes;
        self.lists.push(list);
        Ok(())
    }
}

impl Lists<usize> {
    /// The same lists in IDs.
    pub(super) fn ids(self, g: &Frozen) -> Result<Vec<Vec<Arc<str>>>> {
        let mut out = Lists::new(self.what);
        out.held = self.held;
        for list in self.lists.iter() {
            out.push(to_ids(g, list.iter().copied()))?;
        }
        Ok(out.lists.into_inner())
    }
}
