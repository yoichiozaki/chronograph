//! Where the stack cannot be unwound (`panic = "abort"`, as on WebAssembly), nothing stops a
//! computation: the same interface as `unwind.rs` without effect.

use super::{CancelToken, Question};
use crate::error::Result;

pub(super) fn run<T>(_: &[CancelToken], _: Option<Question>, f: impl FnOnce() -> T) -> Result<T> {
    Ok(f())
}

#[inline(always)]
pub(super) fn poll() {}

#[inline(always)]
pub(crate) fn poll_by(_: usize) {}

#[inline(always)]
pub(crate) fn check() {}

#[inline(always)]
pub(crate) fn last_look() {}

#[inline(always)]
pub(super) fn look_next() {}

#[inline(always)]
pub(crate) fn watched() -> bool {
    false
}

#[derive(Debug, Default)]
pub(crate) struct Ticker;

impl Ticker {
    #[inline(always)]
    pub(crate) fn new() -> Ticker {
        Ticker
    }

    #[inline(always)]
    pub(crate) fn tick(&self) {}

    #[inline(always)]
    pub(crate) fn tick_by(&self, _: usize) {}
}

pub(crate) struct Aside;

impl Aside {
    pub(crate) fn new() -> Aside {
        Aside
    }

    pub(crate) fn last_look(&mut self) -> Result<()> {
        Ok(())
    }
}

pub(super) fn release<T: Send + 'static>(large: T) {
    drop(large);
}

pub(crate) struct Inherited;

pub(crate) fn inherit() -> Inherited {
    Inherited
}

impl Inherited {
    pub(crate) fn run<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        Some(f())
    }
}
