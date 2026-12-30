//! Where the copies of an object are, and what counts as one.
//!
//! An object can have a file of its own and be in packs, and both can be in the trash (see
//! [`gc`](super::gc)). Others move copies meanwhile: from a file into a pack, into the trash and out of it.
//! [`Copies::search`] is the only place that knows the order in which a reader has to look so that it misses
//! none. Everybody else says what kind of copy will do.

use std::io;
use std::path::Path;
use std::sync::Arc;

use super::files::{io_error, read_retrying};
use super::object::{read_header, sha256};
use super::pack::{Entry, Pack, copies_in, is_damage, same_packs};
use super::{COLLECTED_ATTEMPTS, CommitId, Repository};
use crate::error::{Error, Result};

/// A copy of an object.
pub(super) enum Stored<'a> {
    File(&'a Path),
    Packed(&'a Pack, Entry),
}

impl Stored<'_> {
    pub(super) fn path(&self) -> &Path {
        match self {
            Stored::File(path) => path,
            Stored::Packed(pack, _) => &pack.path,
        }
    }

    /// Whether it is there. (The caller has just seen the pack.)
    pub(super) fn exists(&self) -> bool {
        match self {
            Stored::File(path) => path.is_file(),
            Stored::Packed(..) => true,
        }
    }

    pub(super) fn read(&self) -> io::Result<Vec<u8>> {
        match self {
            Stored::File(path) => read_retrying(path),
            Stored::Packed(pack, at) => pack.read(*at),
        }
    }

    pub(super) fn read_header(&self) -> io::Result<Vec<u8>> {
        match self {
            Stored::File(path) => read_header(path),
            Stored::Packed(pack, at) => pack.read_header(*at),
        }
    }
}

/// The copies of one object.
pub(super) struct Copies<'a> {
    repo: &'a Repository,
    id: CommitId,
    packs: Option<&'a Arc<Vec<Pack>>>,
}

impl<'a> Copies<'a> {
    pub(super) fn new(repo: &'a Repository, id: CommitId) -> Self {
        Copies {
            repo,
            id,
            packs: None,
        }
    }

    /// Looks in no other packs than these, if the caller knows them.
    pub(super) fn with_packs(self, packs: Option<&'a Arc<Vec<Pack>>>) -> Self {
        Copies { packs, ..self }
    }

    /// Shows the copies to `look`, which also learns whether each is in the trash, until it answers: the
    /// file, those in packs, and then the same in the trash. One can be moved in between, so the first places
    /// are tried again, and all of them for as long as others replace packs. An error is one of the packs.
    pub(super) fn search<T>(
        &self,
        mut look: impl FnMut(Stored<'_>, bool) -> Option<T>,
    ) -> Result<Option<T>> {
        let object = self.repo.object_path(self.id);
        let mut before = None;
        for _ in 0..COLLECTED_ATTEMPTS {
            if let Some(found) = look(Stored::File(&object), false) {
                return Ok(Some(found));
            }
            let packs = match self.packs {
                Some(packs) => packs.clone(),
                None => self.repo.packs_with(self.id)?,
            };
            let copies = copies_in(&packs, self.id);
            let packed = |trash| copies.iter().filter(move |copy| copy.0.trash == trash);
            for &(pack, at) in packed(false) {
                if let Some(found) = look(Stored::Packed(pack, at), false) {
                    return Ok(Some(found));
                }
            }
            if same_packs(before.as_ref(), &packs) {
                break;
            }
            if let Some(found) = look(Stored::File(&self.repo.trash_path(self.id)), true) {
                return Ok(Some(found));
            }
            for &(pack, at) in packed(true) {
                if let Some(found) = look(Stored::Packed(pack, at), true) {
                    return Ok(Some(found));
                }
            }
            before = Some(packs);
        }
        Ok(None)
    }

    /// Whether there are copies outside of the trash, but none of them is intact. Reads them in full. One that
    /// cannot be read for a reason that says nothing about its content is an error.
    pub(super) fn only_damaged(&self) -> Result<bool> {
        let (mut damaged, mut failed) = (false, None);
        let intact = self.search(|copy, trash| {
            if trash {
                return None;
            }
            match copy.read() {
                Ok(bytes) if sha256(&bytes) == self.id.0 => return Some(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) if !is_damage(&e) && !copy.path().is_dir() => {
                    failed.get_or_insert_with(|| io_error(copy.path(), e));
                }
                _ => damaged = true,
            }
            None
        })?;
        match failed {
            Some(e) if intact.is_none() => Err(e),
            _ => Ok(damaged && intact.is_none()),
        }
    }
}

/// Counts how often something begins again because others change the same files at the same moment. It has an
/// end, so that a mistake or a state that nobody has thought of gives an error and not an endless loop.
pub(super) struct Turns(usize);

impl Turns {
    pub(super) fn new() -> Turns {
        Turns(0)
    }

    /// Whether to begin again.
    pub(super) fn again(&mut self) -> bool {
        self.0 += 1;
        self.0 <= COLLECTED_ATTEMPTS
    }

    /// [`Turns::again`], with an error that names the file at `path` instead of `false`.
    pub(super) fn go_on(&mut self, path: &Path, why: &str) -> Result<()> {
        if self.again() {
            return Ok(());
        }
        Err(Error::Io {
            path: path.display().to_string(),
            message: why.into(),
            raw_os_error: None,
        })
    }
}
