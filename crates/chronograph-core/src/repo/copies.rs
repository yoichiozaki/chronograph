//! Where the copies of an object are, and what counts as one.
//!
//! An object can have a file of its own and be in packs, and both can be in the trash (see
//! [`gc`](super::gc)). Others move copies meanwhile: from a file into a pack, into the trash and out of it.
//! [`Copies::search`] is the only place that knows the order in which a reader has to look so that it misses
//! none. Everybody else says what kind of copy will do.

use std::io;
use std::path::Path;
use std::sync::Arc;

use super::files::{io_error, is_damage, read_retrying};
use super::object::{read_header, sha256};
use super::pack::{Entry, Pack, PackList};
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
    packs: Option<&'a Arc<PackList>>,
    any: bool,
}

impl<'a> Copies<'a> {
    pub(super) fn new(repo: &'a Repository, id: CommitId) -> Self {
        Copies {
            repo,
            id,
            packs: None,
            any: false,
        }
    }

    /// Looks in no other packs than these, if the caller knows them.
    pub(super) fn with_packs(self, packs: Option<&'a Arc<PackList>>) -> Self {
        Copies { packs, ..self }
    }

    /// For whoever compares what it reads with the ID: then any intact copy will do, also one in the trash that the
    /// handle knows. So a long history in the trash is read without a list of the packs for each of its objects.
    pub(super) fn any(self) -> Self {
        Copies { any: true, ..self }
    }

    /// Shows the copies to `look`, which also learns whether each is in the trash, until it answers: the
    /// file, those in packs, and then the same in the trash. One can be moved in between, so the first places
    /// are tried again, and all of them for as long as others replace packs. An error is one of the packs.
    pub(super) fn search<T>(
        &self,
        mut look: impl FnMut(Stored<'_>, bool) -> Option<T>,
    ) -> Result<Option<T>> {
        let object = self.repo.object_path(self.id);
        let mut before: Option<Arc<PackList>> = None;
        for turn in 0..COLLECTED_ATTEMPTS {
            if let Some(found) = look(Stored::File(&object), false) {
                return Ok(Some(found));
            }
            // The first look is at the packs that the handle knows. Others can have written one since, so it is never
            // the last look, and what is in the trash can be a damaged copy of something that is outside by now.
            let known = match self.packs {
                None if turn == 0 => self.repo.packs_known_for(self.id),
                _ => None,
            };
            let is_new = known.is_none();
            let packs = match (self.packs, known) {
                (Some(packs), _) => packs.clone(),
                (None, Some(known)) => known,
                (None, None) => self.repo.current_packs()?,
            };
            for (pack, at) in packs.copies_outside(self.id) {
                if let Some(found) = look(Stored::Packed(pack, at), false) {
                    return Ok(Some(found));
                }
            }
            if before.is_some_and(|before| packs.is_as(&before)) {
                break;
            }
            if is_new || self.any {
                if let Some(found) = look(Stored::File(&self.repo.trash_path(self.id)), true) {
                    return Ok(Some(found));
                }
                for (pack, at) in packs.copies(self.id).filter(|copy| copy.0.trash) {
                    if let Some(found) = look(Stored::Packed(pack, at), true) {
                        return Ok(Some(found));
                    }
                }
            }
            before = is_new.then_some(packs);
        }
        Ok(None)
    }

    /// Whether what is in the file of its own is not the object.
    pub(super) fn is_file_damaged(&self) -> bool {
        let path = self.repo.object_path(self.id);
        match read_retrying(&path) {
            Ok(bytes) => sha256(&bytes) != self.id.0,
            Err(e) => is_damage(&e),
        }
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
