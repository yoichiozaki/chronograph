use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(not(unix))]
use std::time::SystemTime;

use super::copies::Turns;
use super::files::{
    Held, LockFile, Patience, clear_dirs, deleting, entries_in, io_error, is_lost, name_below,
    no_directory, read_entries, remove_empty_dir, retrying, sync_dir, try_create_dirs,
    write_atomic,
};
use super::{CommitId, Repository, publish::PUBLISH_ATTEMPTS};
use crate::cancel::{self, Aside};
use crate::codec::invalid;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// The refs that can be read, and the names of the others with what is wrong with them.
type SoundRefs = (Vec<(String, CommitId)>, Vec<(String, String)>);

/// How many refs [`Repository::refs`] looks at together. On POSIX, their files are open meanwhile.
const REFS_AT_ONCE: usize = if cfg!(unix) { 16 } else { 256 };

/// A ref file as it was read. Writers replace or delete such a file, but never change it.
struct RefFile {
    content: Vec<u8>,
    /// Device and inode number, which no other file gets while this one is open.
    #[cfg(unix)]
    id: (u64, u64),
    #[cfg(unix)]
    _open: fs::File,
    /// The time it was written. Elsewhere the standard library tells no numbers of files, but
    /// writers give every ref file a time of its own ([`write_atomic`]).
    #[cfg(not(unix))]
    id: SystemTime,
}

impl RefFile {
    /// Reads the file of a ref; `None` if there is none.
    fn read(path: &Path) -> Result<Option<RefFile>> {
        let read = || -> io::Result<_> {
            let mut file = fs::File::open(path)?;
            let mut content = Vec::new();
            file.read_to_end(&mut content)?;
            let metadata = file.metadata()?;
            Ok(Some(RefFile {
                content,
                #[cfg(unix)]
                id: {
                    use std::os::unix::fs::MetadataExt;
                    (metadata.dev(), metadata.ino())
                },
                #[cfg(unix)]
                _open: file,
                #[cfg(not(unix))]
                id: metadata.modified()?,
            }))
        };
        let read = retrying(path, || match read() {
            // Absent, below a ref (a file where a directory would be), or a directory: it holds the
            // refs nested below the name, which is not a ref itself.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::NotADirectory
                        | io::ErrorKind::IsADirectory
                ) =>
            {
                Ok(None)
            }
            // Windows does not say that it is a directory.
            Err(_) if path.is_dir() => Ok(None),
            other => other,
        });
        read.map_err(|e| io_error(path, e))
    }

    /// Whether `other` is this file.
    fn is(&self, other: &RefFile) -> bool {
        self.id == other.id && self.content == other.content
    }

    /// The commit that this file of ref `name` holds.
    fn commit(&self, name: &str) -> Result<CommitId> {
        let text = std::str::from_utf8(&self.content).ok();
        text.and_then(|text| text.trim_end().parse().ok())
            .ok_or_else(|| {
                // A server tells this to its clients, which need not know where the repository is.
                invalid(format!(
                    "ref {name:?} is corrupted: the file refs/{name} of the repository holds no \
                     commit ID (if another program has put it there, delete it)"
                ))
            })
    }
}

/// Whether other programs leave files of this name in the directories that they show.
fn is_foreign(name: &str) -> bool {
    let file = name.rsplit('/').next().unwrap_or(name);
    ["desktop.ini", "thumbs.db", "ehthumbs.db"]
        .iter()
        .any(|foreign| file.eq_ignore_ascii_case(foreign))
}

/// `name` with the case of every letter swapped.
fn swap_case(name: &str) -> String {
    let swap = |c: char| {
        if c.is_ascii_uppercase() {
            c.to_ascii_lowercase()
        } else {
            c.to_ascii_uppercase()
        }
    };
    name.chars().map(swap).collect()
}

/// Device names Windows reserves in every directory.
const RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

pub(crate) fn check_ref_name(name: &str) -> Result<()> {
    let segment_ok = |s: &str| {
        let stem = s.split('.').next().unwrap_or(s).to_ascii_lowercase();
        !s.is_empty()
            && !s.starts_with('.')
            && !s.ends_with('.')
            && !s.ends_with(".lock")
            && !RESERVED.contains(&stem.as_str())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    };
    if name.len() <= 200 && name.split('/').all(segment_ok) {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "{name:?} is not a valid ref name: use '/'-separated parts of letters, digits, '-', \
             '_' and '.', not starting or ending with '.', not ending with \".lock\" and not a \
             reserved device name"
        )))
    }
}

impl Repository {
    fn ref_path(&self, name: &str) -> Result<PathBuf> {
        check_ref_name(name)?;
        let mut path = self.root.join("refs");
        for part in name.split('/') {
            path.push(part);
        }
        Ok(path)
    }

    /// The commit a ref points to, `None` if there is no such ref. Names are compared exactly, also
    /// where the file system ignores case: `MAIN` is not `main`.
    pub fn get_ref(&self, name: &str) -> Result<Option<CommitId>> {
        Ok(self.look_up(&[name])?[0])
    }

    /// The commits that refs `names` point to, `None` for each one that does not exist.
    fn look_up(&self, names: &[&str]) -> Result<Vec<Option<CommitId>>> {
        let mut out = vec![None; names.len()];
        let mut files = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let path = self.ref_path(name)?;
            if let Some(file) = RefFile::read(&path)? {
                files.push((i, path, file));
            }
        }
        // Where the file system ignores case, a file opens under every spelling of its name. So ask
        // how it is spelled, and then read it again: if others have deleted or replaced it
        // meanwhile, the answer was about another file, or about none.
        let mut turns = Turns::new();
        while let Some((_, path, _)) = files.first() {
            turns.go_on(path, "the ref moves faster than it can be read")?;
            #[cfg(test)]
            super::tests::look("read");
            let mut listed = HashMap::new();
            let mut moved = Vec::new();
            for (i, path, before) in files {
                let name = names[i];
                let exact =
                    names.len() == 1 && self.is_told(name) || self.is_listed(name, &mut listed)?;
                #[cfg(test)]
                super::tests::look("asked");
                match RefFile::read(&path)? {
                    Some(after) if after.is(&before) => {
                        if exact {
                            out[i] = Some(before.commit(name)?);
                        }
                    }
                    Some(after) => moved.push((i, path, after)),
                    None => {}
                }
            }
            files = moved;
        }
        if out.contains(&None) {
            // There is no such ref, or no repository any more: its volume is not mounted, say.
            self.check()?;
        }
        Ok(out)
    }

    /// Whether the file system tells that the file of ref `name` is spelled like this. That saves
    /// reading directories, but only some do, and none tells the name of a link.
    fn is_told(&self, name: &str) -> bool {
        // Windows and macOS tell the real name. Linux only repeats the question; therefore they are
        // asked with the other spelling.
        fs::canonicalize(self.root.join("refs").join(swap_case(name))).is_ok_and(|real| {
            real.strip_prefix(&self.real_refs)
                .is_ok_and(|real| real == Path::new(name))
        })
    }

    /// Whether the file of ref `name`, which exists under some spelling, has exactly this one in the
    /// directories. They are read unless they are in `listed`, and added to it.
    fn is_listed(
        &self,
        name: &str,
        listed: &mut HashMap<PathBuf, HashSet<OsString>>,
    ) -> Result<bool> {
        #[cfg(test)]
        super::tests::look("not told");
        let mut dir = self.root.join("refs");
        for part in name.split('/') {
            let other = swap_case(part);
            // Without letters there is one spelling. If the other one is not found although the file
            // is there, the file system tells the two apart. On Windows, files of earlier versions
            // may have equal times, so the file may have been gone for a moment: look for its name.
            let alone = other == part
                || cfg!(unix)
                    && fs::symlink_metadata(dir.join(other))
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
            if !alone {
                if !listed.contains_key(&dir) {
                    let entries = entries_in(&dir).map_err(|e| io_error(&dir, e))?;
                    let names = entries.into_iter().map(|(name, _)| name).collect();
                    listed.insert(dir.clone(), names);
                }
                if !listed[&dir].contains(OsStr::new(part)) {
                    return Ok(false);
                }
            }
            dir.push(part);
        }
        Ok(true)
    }

    /// Checks that ref `name` can be created: no ref, and no directory of refs, may have the same
    /// name in other letters' case, because many file systems take the two for one file. The rule
    /// is the same on every file system, so that a repository can be copied to any other
    /// (`InvalidArgument`). Nor can a ref be nested below another (`Io`). `Locked` if there is no
    /// such ref, but somebody holds the lock of one and may be about to create it.
    pub(super) fn check_new_ref(&self, name: &str) -> Result<()> {
        loop {
            return match self.obstacle(name)? {
                None => Ok(()),
                Some(Obstacle::Name(why)) => Err(Error::InvalidArgument(why)),
                Some(Obstacle::Nested(path, message)) => Err(Error::Io {
                    path: path.display().to_string(),
                    message,
                    raw_os_error: None,
                }),
                Some(Obstacle::Lock(path)) if LockFile::remove_dead(&self.root, &path) => continue,
                Some(Obstacle::Lock(path)) => Err(Error::Locked(path.display().to_string())),
            };
        }
    }

    /// What keeps ref `name` from being created, if anything does: a ref rather than a lock, and
    /// that rather than something else. Empty directories left behind are no obstacle and are
    /// removed.
    fn obstacle(&self, name: &str) -> Result<Option<Obstacle>> {
        let mut turns = Turns::new();
        loop {
            let why = format!("the refs around {name:?} move faster than they can be read");
            turns.go_on(&self.root.join("refs"), &why)?;
            if let Some(found) = self.look_around(name)? {
                return Ok(found);
            }
        }
    }

    /// [`Repository::obstacle`], or `None` if what is in the way does not have the name under which it
    /// was found. Where the file system ignores case, a directory opens under every spelling, so one
    /// that others have put in the place of `a` since `a` was listed may be `A`.
    fn look_around(&self, name: &str) -> Result<Option<Option<Obstacle>>> {
        let is_there = |called: &str| self.is_listed(called, &mut HashMap::new());
        let refuse = |why: String| {
            let why = format!("ref {name:?} cannot be created: {why}");
            Ok(Some(Some(Obstacle::Name(why))))
        };
        if name
            .split('/')
            .any(|p| p.to_ascii_lowercase().ends_with(".lock"))
        {
            return refuse("names ending with \".lock\" are lock files".into());
        }
        let nested = |path: PathBuf, while_what: String| {
            let message = format!("{REFUSED}{name:?} cannot be created while {while_what}");
            Ok(Some(Some(Obstacle::Nested(path, message))))
        };
        let refs = self.root.join("refs");
        let left = |file: PathBuf| {
            let called = name_below(&refs, &file).unwrap_or_default();
            if !is_there(&called)? {
                return Ok(None);
            }
            let why = match called.ends_with(".tmp") {
                true => " (an interrupted writer left it behind; a garbage collection deletes it)",
                false => "",
            };
            nested(file, format!("{called:?} exists{why}"))
        };
        let mut held = None;
        let mut dir = refs.clone();
        let mut above = String::new();
        let mut parts = name.split('/').peekable();
        while let Some(part) = parts.next() {
            let is_last = parts.peek().is_none();
            // Everything that concerns this part of the name, under its real name: a file can open
            // under others.
            #[cfg(test)]
            super::tests::look("around");
            let mut entries = entries_in(&dir).map_err(|e| io_error(&dir, e))?;
            entries.retain(|(found, _)| {
                let found = found.to_string_lossy();
                let found = found.strip_suffix(".lock").unwrap_or(&found);
                found.eq_ignore_ascii_case(part)
            });
            entries.sort();
            let mut goes_on = false;
            for (found, is_dir) in entries {
                let path = dir.join(&found);
                let found = found.to_string_lossy();
                let is_same = found == part;
                let in_the_way = if let Some(locked) = found.strip_suffix(".lock") {
                    // The lock of the whole name is the one that its writer takes itself.
                    (locked != part || !is_last).then_some(Held::Lock(path))
                } else if is_same && is_dir != is_last {
                    // The directory that the ref goes into, or the ref itself.
                    goes_on = is_dir;
                    None
                } else if is_dir {
                    clear_dirs(&path, &format!("{above}{found}")).map_err(|e| io_error(&path, e))?
                } else if path.is_file() {
                    Some(Held::Ref)
                } else {
                    // Gone, or a link that leads nowhere.
                    let is_there = fs::symlink_metadata(&path).is_ok();
                    is_there.then_some(Held::Other(path))
                };
                if in_the_way != Some(Held::Ref) {
                    held = held.into_iter().chain(in_the_way).min();
                    continue;
                }
                let path = dir.join(&*found);
                let found = format!("{above}{found}");
                if !is_there(&found)? {
                    return Ok(None);
                }
                return if !is_same {
                    refuse(format!(
                        "{found:?} exists, and names that differ only in letter case are the same \
                         file on many systems"
                    ))
                } else if is_last {
                    nested(path, "refs nested below it exist".into())
                } else {
                    nested(path, format!("ref {found:?} exists"))
                };
            }
            if !goes_on {
                break;
            }
            dir.push(part);
            above.push_str(part);
            above.push('/');
        }
        match held {
            Some(Held::Lock(lock)) => Ok(Some(Some(Obstacle::Lock(lock)))),
            Some(Held::Other(file)) => left(file),
            _ => Ok(Some(None)),
        }
    }

    /// Every ref and the commit it points to, sorted by name.
    pub fn refs(&self) -> Result<Vec<(String, CommitId)>> {
        self.refs_with(|_, e| Err(e))
    }

    /// [`Repository::refs`] as far as they are intact, and what is wrong with the others.
    pub(super) fn sound_refs(&self) -> Result<SoundRefs> {
        let mut damaged = Vec::new();
        let sound = self.refs_with(|name, e| {
            let why = match e {
                Error::InvalidFormat(why) => why,
                Error::Io {
                    message,
                    raw_os_error,
                    ..
                } if is_lost(raw_os_error) => message,
                e => return Err(e),
            };
            damaged.push((name.to_string(), why));
            Ok(())
        })?;
        Ok((sound, damaged))
    }

    /// [`Repository::refs`], which goes on without a ref that cannot be read if `failed` allows that.
    fn refs_with(
        &self,
        mut failed: impl FnMut(&str, Error) -> Result<()>,
    ) -> Result<Vec<(String, CommitId)>> {
        let mut names = Vec::new();
        // The directories still to be read, and what the names of the refs in them begin with.
        let mut dirs = vec![(self.root.join("refs"), String::new())];
        while let Some((dir, above)) = dirs.pop() {
            #[cfg(test)]
            super::tests::look("listing");
            let entries = match read_entries(&dir) {
                // Removed meanwhile with the last ref in it (see `prune_ref_dirs`), and perhaps a
                // ref has its name now.
                Err(e)
                    if !above.is_empty()
                        && matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                {
                    continue;
                }
                other => other.map_err(|e| io_error(&dir, e))?,
            };
            for (entry, is_dir) in entries {
                let name = entry.to_string_lossy();
                if name.starts_with('.') || name.ends_with(".lock") {
                    continue;
                }
                if is_dir {
                    dirs.push((dir.join(&entry), format!("{above}{name}/")));
                } else {
                    names.push(format!("{above}{name}"));
                }
            }
        }
        #[cfg(test)]
        super::tests::step("refs: listed");
        names.retain(|name| check_ref_name(name).is_ok());
        for i in (0..names.len()).rev() {
            if is_foreign(&names[i])
                && let Some(file) = RefFile::read(&self.ref_path(&names[i])?)?
                && file.commit(&names[i]).is_err()
            {
                names.swap_remove(i);
            }
        }
        names.sort();
        let mut out = Vec::new();
        for names in names.chunks(REFS_AT_ONCE) {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            // A ref with another spelling may have taken the place of one that was listed.
            let mut take = |name: &str, id: Option<CommitId>| {
                out.extend(id.map(|id| (name.to_string(), id)));
            };
            match self.look_up(&names) {
                Ok(ids) => names.iter().zip(ids).for_each(|(name, id)| take(name, id)),
                // Which one is it?
                Err(_) => {
                    for name in names {
                        match self.look_up(&[name]) {
                            Ok(ids) => ids.into_iter().for_each(|id| take(name, id)),
                            Err(e) => failed(name, e)?,
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// Compare-and-swap: points ref `name` at `new` (`None` deletes it) if it currently points at
    /// `expected` (`None`: the ref must not exist); `RefConflict` otherwise. `new` can be any stored
    /// commit, also one of another history. Runs under the ref's
    /// lock file (`Locked` if another writer holds it longer than the lock timeout).
    /// `CommitNotFound` if `new` is not stored. A ref and a ref nested below it (`a` and `a/b`)
    /// cannot coexist (`Io`); the directories of nested refs are removed with their last ref.
    /// Deleting a ref that does not exist (`None`, `None`) changes nothing, also for the name of
    /// a directory of nested refs.
    ///
    /// After an error the ref is as it was, with one exception: if its directory cannot be synced
    /// (`Io`), it has moved already, and a crash may take that back. [`Repository::get_ref`] tells.
    ///
    /// Many file systems ignore the case of names, so on every one of them a ref cannot be
    /// created beside a ref or a directory of refs whose name differs from its own only in case
    /// (`InvalidArgument`). Creating a ref waits for whoever holds the lock of a ref that cannot
    /// exist beside it, for one reason or the other, as it does for the lock of `name`.
    pub fn update_ref(
        &self,
        name: &str,
        new: Option<CommitId>,
        expected: Option<CommitId>,
    ) -> Result<()> {
        let (pause, longest) = (Duration::from_millis(1), Duration::from_millis(20));
        let mut patience = Patience::new(self.lock_timeout, pause, longest);
        let mut disturbed = 0;
        loop {
            match self.try_update_ref(name, new, expected, patience.left()) {
                Ok(Attempt::Done) => return Ok(()),
                Ok(Attempt::Disturbed(_)) if disturbed < 3 => {
                    disturbed += 1;
                    continue;
                }
                Ok(Attempt::Disturbed(_)) if disturbed < 100 => disturbed += 1,
                Ok(Attempt::Disturbed(e)) => return Err(e),
                Err(Error::Locked(_)) if !patience.is_over(None) => {}
                Err(e @ Error::Cancelled { .. }) => {
                    // At the last moment, and everything is cleaned up by now.
                    cancel::check();
                    return Err(e);
                }
                Err(e) => return Err(e),
            }
            // Two writers that create refs that exclude each other have given way to each other, or
            // one removes the empty directories of the other as fast as they are created. Pauses of
            // random length let one of them go first.
            #[cfg(test)]
            super::tests::step("ref: pause");
            patience.pause(true);
        }
    }

    /// [`Repository::update_ref`], waiting for the ref's own lock as long as `patience` lasts. If
    /// somebody holds the lock of a ref that cannot exist beside the one that this creates, it gives
    /// up its lock and fails at once (`Locked`), so that no two writers wait for each other.
    fn try_update_ref(
        &self,
        name: &str,
        new: Option<CommitId>,
        expected: Option<CommitId>,
        patience: Duration,
    ) -> Result<Attempt> {
        let path = self.ref_path(name)?;
        if let Some(id) = new
            && !self.try_contains(id)?
        {
            return Err(self.not_stored(id));
        }
        let conflict = |actual: Option<CommitId>| Error::RefConflict {
            name: name.into(),
            expected: expected.map(|c| c.to_string()),
            actual: actual.map(|c| c.to_string()),
        };
        let dir = path.parent().expect("refs live in a directory");
        let creates = new.is_some() && expected.is_none();
        if creates {
            if self.get_ref(name)?.is_none() {
                // Before a directory is created, which would be in the way of a ref of that name;
                // the check that counts is under the lock.
                self.check_new_ref(name)?;
            }
            let refs = self.root.join("refs");
            if !refs.is_dir() {
                self.check()?;
                return Err(no_directory(&refs));
            }
            if let Err((at, e)) = try_create_dirs(dir, &refs) {
                return match e.kind() {
                    // Another writer has removed a directory with the last ref in it, or has
                    // created a ref in its place.
                    io::ErrorKind::NotFound
                    | io::ErrorKind::AlreadyExists
                    | io::ErrorKind::NotADirectory => Ok(Attempt::Disturbed(io_error(at, e))),
                    _ => Err(io_error(at, e)),
                };
            }
            #[cfg(test)]
            super::tests::look("dirs");
        }
        let mut lock = path.clone().into_os_string();
        lock.push(".lock");
        let Some(held) = LockFile::acquire(&self.root, PathBuf::from(lock), patience)? else {
            self.check()?;
            return match expected {
                _ if creates => Ok(Attempt::Disturbed(no_directory(dir))),
                // Without its directory the ref does not exist: nothing to move or delete.
                None => Ok(Attempt::Done),
                Some(_) => Err(conflict(None)),
            };
        };
        #[cfg(test)]
        super::tests::step("ref: locked");
        let mut finish = Aside::new();
        // What can still keep the ref from moving: the call was cancelled, or its lock is gone.
        let mut last = || finish.last_look().and_then(|()| held.check());
        let actual = self.get_ref(name)?;
        let refused = if actual != expected {
            Some(conflict(actual))
        } else if creates {
            // Every other writer has left its lock before it looks, too, so one of the two sees the
            // other. A lock that is gone at the first look has given way to its ref at the second.
            let look = || self.check_new_ref(name);
            look().and_then(|()| look()).err()
        } else {
            None
        };
        if refused.is_some() || new.is_none() && actual.is_none() {
            if actual.is_none() {
                // `path` may be the directory of other refs, which stay.
                drop(held);
                self.prune_ref_dirs(dir);
            }
            return refused.map_or(Ok(Attempt::Done), Err);
        }
        if let Some(old) = actual
            && new != actual
            && !new.is_some_and(|id| self.links_of(id).is_ok_and(|l| l.iter().any(|c| c == old)))
        {
            // Perhaps no ref reaches it any more: its minimum age counts from now. Best effort,
            // because the ref can be moved without the right to touch the commit.
            let _ = self.touch(old);
        }
        match new {
            Some(id) => {
                let content = format!("{id}\n");
                let ready = || self.require(id);
                let written = write_atomic(&path, content.as_bytes(), false, ready, last);
                if creates && !matches!(written, Ok(true)) {
                    drop(held);
                    self.prune_ref_dirs(dir);
                }
                Ok(match written? {
                    true => Attempt::Done,
                    // Somebody is about to create a ref below this one, and will see the lock.
                    false => {
                        let is_dir = io::ErrorKind::IsADirectory;
                        Attempt::Disturbed(io_error(&path, is_dir.into()))
                    }
                })
            }
            None => {
                #[cfg(test)]
                super::tests::step("ref: delete");
                let removed = deleting(&path, || match last() {
                    Ok(()) => fs::remove_file(&path).map(Ok),
                    Err(e) => Ok(Err(e)),
                });
                match removed {
                    Ok(looked) => {
                        looked?;
                        #[cfg(test)]
                        super::tests::observe(super::tests::Event::Removed(path.clone()));
                        sync_dir(dir)?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_error(&path, e)),
                }
                drop(held);
                self.prune_ref_dirs(dir);
                Ok(Attempt::Done)
            }
        }
    }

    /// Removes the empty directories from `dir` up to the `refs` directory, left behind once
    /// the last ref nested in them is gone. Best effort: a directory holding a ref or a lock
    /// stays, and a writer whose directory disappears creates it again.
    fn prune_ref_dirs(&self, dir: &Path) {
        let refs = self.root.join("refs");
        let mut cur = dir;
        while cur != refs && cur.starts_with(&refs) && remove_empty_dir(cur).is_ok() {
            match cur.parent() {
                Some(parent) => cur = parent,
                None => break,
            }
        }
    }

    /// The version ref `name` points to (`RefNotFound` if there is none).
    pub fn checkout(&self, name: &str) -> Result<Snapshot> {
        match self.tip(name)? {
            Some((_, tip)) => Ok(tip),
            None => Err(Error::RefNotFound(name.into())),
        }
    }

    /// The commit ref `name` points to and its version, `None` if there is no such ref.
    pub(super) fn tip(&self, name: &str) -> Result<Option<(CommitId, Snapshot)>> {
        let mut attempts = 0;
        loop {
            let Some(id) = self.get_ref(name)? else {
                return Ok(None);
            };
            #[cfg(test)]
            super::tests::step("tip: read");
            match self.load(id) {
                // The ref has moved on, and a garbage collection removed what it held before.
                Err(Error::CommitNotFound(_))
                    if attempts < PUBLISH_ATTEMPTS && self.get_ref(name)? != Some(id) =>
                {
                    attempts += 1;
                }
                loaded => return Ok(Some((id, loaded?))),
            }
        }
    }
}

/// How an attempt to update a ref ends if nothing speaks against it.
enum Attempt {
    Done,
    /// Another writer has created or removed something on the way, which has led to this error.
    Disturbed(Error),
}

/// What keeps a ref from being created (see [`Repository::obstacle`]), and how that is said.
enum Obstacle {
    /// Its name, which not every file system can tell from another.
    Name(String),
    /// Another ref at this path, refs in the directory there (`a` and `a/b` cannot both exist), or
    /// a file that is neither a ref nor a lock and keeps such a directory from being removed.
    Nested(PathBuf, String),
    /// The lock file of a writer that may be about to create a ref that excludes this one.
    Lock(PathBuf),
}

/// How the message of [`Obstacle::Nested`] begins.
const REFUSED: &str = "ref ";

/// Why a ref cannot be created beside what there is, if `error` says that. A server passes it on to
/// its clients, which may not know paths and errors of its file system.
pub(crate) fn refusal(error: &Error) -> Option<&str> {
    match error {
        Error::Io { message, .. } if message.starts_with(REFUSED) => Some(message),
        _ => None,
    }
}

/// Checks that `names` can be created side by side (see [`Repository::check_new_ref`]).
pub(super) fn check_new_refs(names: &[&str]) -> Result<()> {
    // Every name and every directory of one, by its lowercase form: its spelling, and whether it
    // is a ref.
    let mut seen: HashMap<String, (&str, bool)> = HashMap::new();
    for name in names {
        for end in name.match_indices('/').map(|(i, _)| i).chain([name.len()]) {
            let (part, is_ref) = (&name[..end], end == name.len());
            if let Some((other, other_is_ref)) =
                seen.insert(part.to_ascii_lowercase(), (part, is_ref))
                && (other != part || is_ref || other_is_ref)
            {
                return Err(Error::InvalidArgument(format!(
                    "the refs {other:?} and {part:?} of the source cannot be created together: \
                     names that differ only in letter case are the same file on many systems, and \
                     a ref cannot be nested below another (delete or rename one of them there)"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{
        files::{create_dirs, parent_dir},
        tests::*,
    };
    use super::*;
    use crate::graph::Graph;
    use std::cell::{Cell, RefCell};
    use std::fs::OpenOptions;
    use std::rc::Rc;
    use std::time::SystemTime;

    /// A file below `refs` at one moment: its name and its content.
    type State = Option<(&'static str, &'static str)>;

    /// Runs `f`, which looks at refs, in state `begin`; at the steps given it changes to those of
    /// `plan`. Returns the result and the states there were. With `coarse`, all files have the same
    /// time.
    fn while_changing<T>(
        repo: &Repository,
        begin: State,
        plan: &[(usize, State)],
        coarse: bool,
        f: impl FnOnce() -> T,
    ) -> (T, Vec<State>) {
        let refs = repo.path().join("refs");
        let change = move |from: State, to: State| {
            if let Some((name, _)) = from {
                fs::remove_file(refs.join(name)).unwrap();
                let dirs = Path::new(name).ancestors().skip(1);
                for dir in dirs.filter(|dir| *dir != Path::new("")) {
                    fs::remove_dir(refs.join(dir)).unwrap();
                }
            }
            if let Some((name, content)) = to {
                let path = refs.join(name);
                create_dirs(parent_dir(&path)).unwrap();
                write_atomic(&path, content.as_bytes(), false, || Ok(()), || Ok(())).unwrap();
                if coarse {
                    let file = OpenOptions::new().write(true).open(&path).unwrap();
                    file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
                }
            }
        };
        change(None, begin);
        let states = Rc::new(RefCell::new(vec![begin]));
        let (seen, plan, others) = (states.clone(), plan.to_vec(), change.clone());
        let mut steps = 0;
        let hook = move |_: &str| {
            for (_, state) in plan.iter().filter(|(at, _)| *at == steps) {
                let last = *seen.borrow().last().unwrap();
                others(last, *state);
                seen.borrow_mut().push(*state);
            }
            steps += 1;
        };
        LOOKS.set(true);
        let out = interleaved(hook, f);
        LOOKS.set(false);
        let states = states.take();
        change(*states.last().unwrap(), None);
        (out, states)
    }

    /// The refs around a new one are looked at directory by directory, and others can replace one of
    /// these by one with another spelling meanwhile. (If nothing is found, the writer takes its lock and
    /// looks again, and then nobody can.)
    #[test]
    fn a_new_ref_is_refused_for_what_was_there_at_some_moment() {
        const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n";
        let tmp = TempDir::new("around");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let there = ["a", "A", "a/b", "A/b", "a/B", "A/B", "a/b/c"].map(|name| Some((name, ID)));
        let states: Vec<State> = there.into_iter().chain([None]).collect();
        for name in ["a", "a/b", "a/b/c", "a/b/c/d"] {
            let look = |begin: State, plan: &[(usize, State)]| {
                let look = || match repo.obstacle(name).unwrap()? {
                    Obstacle::Name(why) | Obstacle::Nested(_, why) => Some(why),
                    Obstacle::Lock(path) => panic!("no lock is there: {path:?}"),
                };
                while_changing(&repo, begin, plan, false, look).0
            };
            let alone: Vec<_> = states.iter().map(|&state| look(state, &[])).collect();
            for (i, &begin) in states.iter().enumerate() {
                for (j, &end) in states.iter().enumerate() {
                    for step in 0..3 {
                        let found = look(begin, &[(step, end)]);
                        let right = found.is_none() || found == alone[i] || found == alone[j];
                        assert!(
                            right,
                            "{name} from {begin:?} to {end:?} at {step}: {found:?}"
                        );
                    }
                }
            }
        }
    }

    /// Others create, move and delete refs while somebody looks at them, and where the file system
    /// ignores case, a file opens under every spelling.
    #[test]
    fn a_look_at_a_ref_finds_what_it_held_at_some_moment() {
        const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n";
        const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n";
        let tmp = TempDir::new("look");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        // `refs` looks at several refs together.
        fs::write(repo.path().join("refs").join("zoo"), A).unwrap();
        let id = |content: &str| content.trim_end().parse::<CommitId>().unwrap();
        let held = |state: &State, name: &str| -> Option<CommitId> {
            let (_, content) = state.filter(|(spelled, _)| *spelled == name)?;
            Some(id(content))
        };
        let check = |names: &[&str], begin: State, plan: &[(usize, State)], coarse: bool| {
            for name in names {
                let look = || repo.get_ref(name);
                let (found, states) = while_changing(&repo, begin, plan, coarse, look);
                let held: Vec<_> = states.iter().map(|state| held(state, name)).collect();
                let right = found.as_ref().is_ok_and(|found| held.contains(found));
                assert!(right, "{name} from {begin:?} by {plan:?}: {found:?}");
            }
            let (found, states) = while_changing(&repo, begin, plan, coarse, || repo.refs());
            let mut found = found.unwrap();
            assert_eq!(found.pop(), Some(("zoo".into(), id(A))));
            for (name, id) in found {
                let right = states.iter().any(|state| held(state, &name) == Some(id));
                assert!(right, "refs from {begin:?} by {plan:?}: {name} {id}");
            }
        };
        // One change: of a ref, of a nested one or its directory, or of a lock file.
        let refs = |one, other| [None, Some((one, A)), Some((other, A)), Some((other, B))];
        for (states, names) in [
            (refs("main", "MAIN"), &["main", "MAIN"][..]),
            (refs("team/x", "Team/x"), &["team/x", "Team/x", "team/X"]),
            (refs("team/x", "team/X"), &["team/x", "team/X"]),
            (refs("team/x", "team"), &["team/x", "team"]),
            (
                [None, Some(("x.lock", "")), Some(("x.lock", "1\n")), None],
                &["x.LOCK"],
            ),
        ] {
            for begin in states.into_iter().skip(1) {
                for (at, end) in (0..6).flat_map(|at| states.map(|end| (at, end))) {
                    check(names, begin, &[(at, end)], false);
                }
            }
        }
        // Two changes, at one step or at two.
        let states = [None, Some(("main", A)), Some(("MAIN", B))];
        let steps = (0..4).flat_map(|i| (i..4).map(move |j| (i, j)));
        for (i, j) in steps {
            for (begin, one, two) in [(1, 0, 1), (1, 0, 2), (1, 2, 0), (1, 2, 1)] {
                let plan = [(i, states[one]), (j, states[two])];
                check(&["main", "MAIN"], states[begin], &plan, false);
                if one == 0 {
                    // Earlier versions leave the time to the clock of the file system, which stands
                    // still for milliseconds.
                    check(&["MAIN"], states[begin], &plan, true);
                }
            }
        }
        // Another file at every step: the look ends without an answer.
        let moves = |k| (k, Some(("main", [A, B][k % 2])));
        let plan: Vec<_> = (0..1000).map(moves).collect();
        let look = || repo.get_ref("main");
        match while_changing(&repo, states[1], &plan, false, look).0 {
            Err(Error::Io { message, .. }) => assert!(message.contains("faster"), "{message}"),
            other => panic!("{other:?}"),
        }
    }

    /// While one writer creates a ref, another one waits that would create one that excludes it: the
    /// same with another spelling, or one above or below it. The two have different lock files.
    #[test]
    fn a_ref_is_not_created_beside_one_that_is_being_created() {
        let tmp = TempDir::new("spellings");
        let id = Graph::directed().commit("root");
        for (i, (one, other)) in [
            ("main", "MAIN"),
            ("MAIN", "main"),
            ("team/x", "team/X"),
            ("Team/x", "team/x"),
            ("Team/x", "team/y"),
            ("a", "A/b"),
            ("A/b", "a"),
            ("a", "a/b"),
            ("a/b", "a"),
            ("a", "a/b/c"),
            ("a/b/c", "a"),
        ]
        .into_iter()
        .enumerate()
        {
            let path = tmp.0.join(i.to_string());
            let repo = Repository::init(&path).unwrap();
            let id = repo.store(&id).unwrap();
            let late = Repository::open(&path).unwrap();
            let late = late.with_lock_timeout(Duration::from_millis(30));
            let found = Rc::new(RefCell::new(Vec::new()));
            let results = found.clone();
            let hook = move |at: &str| {
                if at == "ref: locked" && results.borrow().is_empty() {
                    let result = late.update_ref(other, Some(id), None);
                    results.borrow_mut().push(result);
                }
            };
            interleaved(hook, || repo.update_ref(one, Some(id), None)).unwrap();
            let late = found.take().pop().unwrap();
            assert!(matches!(late, Err(Error::Locked(_))), "{other}: {late:?}");
            assert_eq!(repo.refs().unwrap(), [(one.to_string(), id)]);
            let late = repo.update_ref(other, Some(id), None);
            assert!(late.is_err(), "{one}, {other}");
        }
    }

    /// Another writer that deletes the last ref in a directory removes it, although somebody is
    /// about to create a ref there.
    #[test]
    fn a_ref_is_created_whoever_removes_its_directories() {
        let tmp = TempDir::new("dirs");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let id = repo.store(&Graph::directed().commit("root")).unwrap();
        let steps = Rc::new(Cell::new(0));
        let mut at = 0;
        while at <= steps.get() {
            // Yet another one may create them again.
            for again in [false, true] {
                let (dir, count) = (repo.path().join("refs").join("p"), steps.clone());
                count.set(0);
                let hook = move |step: &str| {
                    if step == "dirs" {
                        if count.get() == at && clear_dirs(&dir, "p").is_ok() && again {
                            fs::create_dir_all(dir.join("q")).unwrap();
                        }
                        count.set(count.get() + 1);
                    }
                };
                LOOKS.set(true);
                let made = interleaved(hook, || repo.update_ref("p/q/c", Some(id), None));
                LOOKS.set(false);
                assert!(made.is_ok(), "{at} {again}: {made:?}");
                assert_eq!(repo.refs().unwrap(), [("p/q/c".to_string(), id)]);
                repo.update_ref("p/q/c", None, Some(id)).unwrap();
            }
            at += 1;
        }
        // Before and after each of the two directories is created, and before the lock file is.
        assert_eq!(steps.get(), 5);
    }

    /// Whoever creates `P` removes the empty directory `p`, and begins again when it is back, as fast as
    /// somebody else can create it for `p/q`. One of them has to wait until the other is done.
    #[test]
    fn two_writers_do_not_keep_each_other_busy_with_directories() {
        let tmp = TempDir::new("rivals");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let id = repo.store(&Graph::directed().commit("root")).unwrap();
        let (dir, mut busy) = (repo.path().join("refs").join("p"), true);
        let hook = move |step: &str| match step {
            "ref: pause" => busy = false,
            "dirs" if busy => {
                clear_dirs(&dir, "p").unwrap();
            }
            _ => {}
        };
        LOOKS.set(true);
        let made = interleaved(hook, || repo.update_ref("p/q", Some(id), None));
        LOOKS.set(false);
        made.unwrap();
        assert_eq!(repo.refs().unwrap(), [("p/q".to_string(), id)]);
    }

    /// Somebody who does not look for locks, as earlier versions do not, puts a directory in the
    /// place of a ref that is being created, or a ref in it, or a ref in the place of its directory.
    #[test]
    fn a_ref_is_created_or_refused_whatever_comes_into_its_way() {
        let tmp = TempDir::new("way");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let id = repo.store(&Graph::directed().commit("root")).unwrap();
        let refs = repo.path().join("refs");
        for (name, other, is_ref) in [("a", "a/q", false), ("a", "a/q", true), ("a/b", "a", true)] {
            let (steps, mut at, mut refused) = (Rc::new(Cell::new(0)), 0, 0);
            while at <= steps.get() {
                let (count, path) = (steps.clone(), refs.join(other));
                count.set(0);
                let hook = move |_: &str| {
                    if count.get() == at {
                        // Not possible any more once the ref or its directory is there.
                        let dir = if is_ref { parent_dir(&path) } else { &path };
                        let _ = fs::create_dir_all(dir);
                        if is_ref {
                            let _ = fs::write(&path, format!("{id}\n"));
                        }
                    }
                    count.set(count.get() + 1);
                };
                LOOKS.set(true);
                let made = interleaved(hook, || repo.update_ref(name, Some(id), None));
                LOOKS.set(false);
                let there: Vec<String> = repo.refs().unwrap().into_iter().map(|r| r.0).collect();
                if let Err(e) = &made {
                    assert!(
                        is_ref && refusal(e).is_some(),
                        "{name}, {other}, {at}: {e:?}"
                    );
                    refused += 1;
                }
                let wanted = if made.is_ok() { name } else { other };
                assert_eq!(there, [wanted], "{name}, {other}, {at}");
                repo.update_ref(wanted, None, Some(id)).unwrap();
                at += 1;
            }
            assert!(
                at > 5 && (refused > 0) == is_ref,
                "{name}, {other}: {refused} of {at}"
            );
        }
    }

    /// The time of a ref file tells it from others where numbers do not.
    #[cfg(windows)]
    #[test]
    fn a_ref_file_has_the_precise_time_of_its_writing() {
        let tmp = TempDir::new("precise");
        let path = tmp.0.join("ref");
        for _ in 0..40 {
            let begun = SystemTime::now();
            write_atomic(&path, b"x", false, || Ok(()), || Ok(())).unwrap();
            let time = fs::metadata(&path).unwrap().modified().unwrap();
            assert!(begun <= time && time <= SystemTime::now());
        }
    }
}
