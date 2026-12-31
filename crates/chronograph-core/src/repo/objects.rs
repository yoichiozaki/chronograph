use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::hash::Hash;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard};
use std::time::SystemTime;

use super::copies::{Copies, Stored, Turns};
use super::files::{Unwritten, io_error, parent_dir, sync_dir, try_create_dirs, try_write_atomic};
use super::object::{
    Object, decode_object, encode_object, known_id, known_links, links_in, remake, sha256,
    verify_object,
};
use super::pack::{Pack, PackList, PackWriter};
use super::{COLLECTED_ATTEMPTS, CommitId, Links, Repository, publish::again, transfer::walk_page};
use crate::cancel::{self, Aside, poll};
use crate::codec::invalid;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::travel::Rewound;
use crate::version::{VersionMeta, contained, contained_until, have_one_root};

/// The versions that commits are still to be made on, by a key. Each is let go of when the last
/// commit that links to it has taken it, so that making a long history again does not keep the
/// graphs of all its versions in memory.
pub(super) struct Bases<K> {
    links: HashMap<K, usize>,
    versions: HashMap<K, Snapshot>,
}

impl<K: Copy + Eq + Hash> Bases<K> {
    /// `links` names the version that each link of the commits to be made leads to.
    pub(super) fn new(links: impl IntoIterator<Item = K>) -> Self {
        let mut count = HashMap::new();
        for link in links {
            *count.entry(link).or_insert(0) += 1;
        }
        Bases {
            links: count,
            versions: HashMap::new(),
        }
    }

    fn has(&self, key: K) -> bool {
        self.versions.contains_key(&key)
    }

    /// Keeps `version` if a link leads to it.
    pub(super) fn add(&mut self, key: K, version: &Snapshot) {
        if self.links.contains_key(&key) {
            self.versions.insert(key, version.clone());
        }
    }

    /// The version that a link leads to, once per link.
    pub(super) fn take(&mut self, key: K) -> Snapshot {
        let links = self.links.get_mut(&key).expect("the link was counted");
        *links -= 1;
        let version = if *links == 0 {
            self.versions.remove(&key)
        } else {
            self.versions.get(&key).cloned()
        };
        version.expect("a version is made before those that link to it")
    }
}

/// From how many commits on, storing them together writes a pack: with one sync instead of two for each.
pub(super) const PACKED_AT_ONCE: usize = 64;

/// One commit as stored in a repository (see [`Repository::log`]).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CommitInfo {
    /// The commit's ID.
    pub id: CommitId,
    /// Its parent's ID (`None` for a root).
    pub parent: Option<CommitId>,
    /// For a merge, the ID of the version it merged (see [`crate::merge`]); `None` for other
    /// commits, and for merges stored by builds that did not keep it.
    pub merged: Option<CommitId>,
    /// The commit message.
    pub message: String,
    /// The commit timestamp, if any.
    pub timestamp: Option<i64>,
}

/// A snapshot that contains the version (as itself, an ancestor, or merged into it), and the
/// version.
pub(super) type Remembered = (Snapshot, Arc<VersionMeta>);

impl Repository {
    pub(super) fn object_path(&self, id: CommitId) -> PathBuf {
        let hex = id.to_string();
        self.root.join("objects").join(&hex[..2]).join(&hex[2..])
    }

    /// Where object `id` is while a garbage collection decides whether to delete it (see [`gc`]):
    /// "in the trash", in the same directory under another name.
    pub(super) fn trash_path(&self, id: CommitId) -> PathBuf {
        self.object_path(id).with_extension("trash")
    }

    /// Whether the commit (and therefore its whole history) is stored. This looks at the disk, not
    /// at what the handle remembers, so it is `false` once a collection has deleted the commit,
    /// also when [`Repository::load`] still returns it from memory. It forgets nothing. `false` as well if that
    /// cannot be found out: [`Repository::try_contains`] tells the two apart.
    pub fn contains(&self, id: CommitId) -> bool {
        self.try_contains(id).unwrap_or(false)
    }

    /// [`Repository::contains`], or the error that [`Repository::load`] gives if the commit is in no place that
    /// can be read and there is a pack that cannot (a missing right, or a format to come).
    pub fn try_contains(&self, id: CommitId) -> Result<bool> {
        Ok(self.trashed(id, None)?.is_some())
    }

    /// Whether each of `ids` is stored, as [`Repository::contains`] says it, but without a new look for
    /// packs for each of them.
    pub(super) fn contains_all(&self, ids: &[CommitId]) -> Result<Vec<bool>> {
        let mut packs = self.current_packs()?;
        for _ in 0..COLLECTED_ATTEMPTS {
            let mut there = Vec::with_capacity(ids.len());
            for &id in ids {
                poll();
                there.push(self.trashed(id, Some(&packs))?.is_some());
            }
            // An object can have moved into another pack meanwhile.
            let now = self.current_packs()?;
            if now.is_as(&packs) || !there.contains(&false) {
                return Ok(there);
            }
            packs = now;
        }
        ids.iter().map(|&id| self.try_contains(id)).collect()
    }

    /// Whether object `id` is stored outside of the trash.
    pub(super) fn is_outside(&self, id: CommitId) -> Result<bool> {
        Ok(self.object_path(id).is_file() || self.is_packed(id)?)
    }

    /// The commits of `id`'s history that are only in the trash, oldest first; none if `id` is not
    /// in the trash. The histories of commits outside of it are safe (see [`gc`]) and not looked
    /// at. `None` if a commit is nowhere. Looks in `packs` if the caller knows them, otherwise in those
    /// that there are, with one list of them for all that is in the trash.
    fn trashed(
        &self,
        id: CommitId,
        packs: Option<&Arc<PackList>>,
    ) -> Result<Option<Vec<CommitId>>> {
        let (mut unknown, mut listed) = (None, packs.cloned());
        let links = |c: CommitId| {
            let nowhere = || Error::CommitNotFound(c.to_string());
            let look = |packs| {
                let copies = Copies::new(self, c).with_packs(packs);
                copies.search(|copy, trash| {
                    if !trash {
                        return copy.exists().then_some(None);
                    }
                    let header = copy.read_header().ok()?;
                    links_in(c, &header).ok().map(Some)
                })
            };
            let mut found = listed.as_ref().map_or(Ok(None), |list| look(Some(list)));
            if packs.is_none() && matches!(found, Ok(None)) {
                found = look(None);
                if matches!(found, Ok(Some(Some(_)))) {
                    listed = self.packs_at_hand().ok(); // (It has been read for that.)
                }
            }
            let found = found.map_err(|e| {
                unknown = Some(e);
                nowhere()
            })?;
            let links = found.ok_or_else(nowhere)?;
            links.map(|links| self.agreed(c, links)).transpose()
        };
        let trashed = oldest_first(&[id], links, cyclic).ok();
        unknown.map_or(Ok(trashed), Err)
    }

    /// Makes sure that a garbage collection will not delete commit `id` once the caller has built
    /// on it: stores what is in the trash again (see [`gc`]). `false` if the commit is not stored
    /// (any more).
    pub(super) fn secure(&self, id: CommitId) -> Result<bool> {
        for _ in 0..COLLECTED_ATTEMPTS {
            let Some(trashed) = self.trashed(id, None)? else {
                break;
            };
            match self.store_again(&trashed) {
                Err(Error::CommitNotFound(_)) => {} // Deleted since: look again.
                other => return other.map(|()| true),
            }
        }
        Ok(false)
    }

    /// Stores `ids`, which are in the trash, outside of it again, each after those among them that it links to, and
    /// returns once they are durable. The copies in the trash stay: only a collection empties it.
    pub(super) fn store_again(&self, ids: &[CommitId]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        // Another writer may have been here first, and may not have synced it yet.
        let (packs, mut dirs) = (self.current_packs()?, BTreeSet::new());
        let mut missing = Vec::new();
        for &id in ids {
            let path = self.object_path(id);
            match path.is_file() {
                true => drop(dirs.insert(parent_dir(&path).to_path_buf())),
                false if packs.has(id) => drop(dirs.insert(self.packs_dir())),
                false => missing.push(id),
            }
        }
        dirs.iter().try_for_each(|dir| sync_dir(dir))?;
        #[cfg(test)]
        super::tests::step("again");
        let read = |id| {
            #[cfg(test)]
            if id != missing[0] {
                super::tests::step("again");
            }
            self.read_checked(id).map(Cow::Owned)
        };
        let links = |&id: &CommitId| Ok((id, links_in(id, &self.read_checked(id)?)?));
        let ready = || self.require_links(missing.iter().map(links));
        let alone = |&id: &CommitId, bytes: &[u8]| self.write_new(id, links_in(id, bytes)?, bytes);
        self.store_together(&missing, |&id| id, |&id| read(id), ready, alone)
            .map(drop)
    }

    /// Makes sure that a garbage collection will not delete what `objects`, each after those among them that it links
    /// to, link to apart from each other.
    fn require_links(
        &self,
        objects: impl Iterator<Item = Result<(CommitId, Links)>>,
    ) -> Result<()> {
        let (mut before, mut outside) = (HashSet::new(), HashSet::new());
        for object in objects {
            let (id, links) = object?;
            outside.extend(links.iter().filter(|link| !before.contains(link)));
            before.insert(id);
        }
        outside.into_iter().try_for_each(|link| self.require(link))
    }

    /// [`Repository::secure`], with `CommitNotFound` instead of `false`.
    pub(super) fn require(&self, id: CommitId) -> Result<()> {
        if self.secure(id)? {
            Ok(())
        } else {
            Err(self.not_stored(id))
        }
    }

    /// `CommitNotFound` for `id`, or `Io` if the whole repository has gone.
    pub(super) fn not_stored(&self, id: CommitId) -> Error {
        let gone = self.check().err();
        gone.unwrap_or_else(|| Error::CommitNotFound(id.to_string()))
    }

    /// Makes commit `id` count as used just now, which is what the minimum age of a garbage
    /// collection is measured from; `false` if it is not stored. Without the right to do that, or if it is in a
    /// pack and there is a directory in the place of its file, it is stored all the same (`true`).
    pub(super) fn touch(&self, id: CommitId) -> Result<bool> {
        let path = self.object_path(id);
        let mut turns = Turns::new();
        while self.secure(id)? {
            turns.go_on(&path, "others move the commit faster than it can be used")?;
            #[cfg(test)]
            super::tests::step("touch: found");
            let mut options = OpenOptions::new();
            options.write(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
                // Windows grants this for a file that is read-only, too.
                options.access_mode(FILE_WRITE_ATTRIBUTES);
            }
            let file = options.open(&path);
            #[cfg(test)]
            super::tests::step("touch: opened");
            match file.and_then(|f| f.set_modified(SystemTime::now())) {
                // Otherwise a collection has moved it, perhaps after a look at its age.
                Ok(()) if path.is_file() => return Ok(true),
                Err(e) if e.kind() != io::ErrorKind::NotFound || self.is_packed(id)? => {
                    // On POSIX only its owner may set the time of a file, but everybody who can
                    // write to the directory can put an equal file in its place. A pack never changes,
                    // so an object in one gets a file of its own, which has the new time.
                    let only_packed = || Ok::<_, Error>(!path.is_file() && self.is_packed(id)?);
                    let bytes = match self.read_checked(id) {
                        Err(Error::CommitNotFound(_)) => continue, // Deleted since: look again.
                        // Nobody would have read it if it had a file whose time can be set.
                        Err(Error::InvalidFormat(_)) if only_packed()? => return Ok(true),
                        bytes => bytes?,
                    };
                    let links = links_in(id, &bytes)?;
                    let dir = self.make_fan_out(&path)?;
                    let written =
                        dir.and_then(|()| self.try_write_new(&path, links, &bytes, false, None));
                    return match written {
                        Err(e) if e.is_denied() => Ok(true),
                        // A directory in the place of its file.
                        Err(Unwritten {
                            kind: Some(io::ErrorKind::IsADirectory),
                            ..
                        }) if self.is_packed(id)? => Ok(true),
                        // What it links to is deleted since, unless the disk has lost it.
                        Err(Unwritten {
                            error: Error::CommitNotFound(_),
                            ..
                        }) => {
                            if self.has_hole(id, links)? {
                                return Ok(true);
                            }
                            continue;
                        }
                        // What it links to is damaged, and only in the trash.
                        Err(Unwritten {
                            error: Error::InvalidFormat(_),
                            ..
                        }) if only_packed()? => Ok(true),
                        written => written.map(|()| true).map_err(|e| e.error),
                    };
                }
                _ => {}
            }
        }
        Ok(false)
    }

    /// Whether a pack outside of the trash says that commit `id` was stored between `begun` and now. (The clock of
    /// a file system can be another one. Then this is `false`.)
    pub(super) fn is_packed_since(&self, id: CommitId, begun: SystemTime) -> Result<bool> {
        let packs = self.packs_with(id)?;
        let since = begun..=SystemTime::now();
        let mut copies = packs.copies_outside(id);
        Ok(copies.any(|(_, at)| since.contains(&at.time())))
    }

    /// Whether something that commit `id` links to is nowhere although the commit is there. A garbage
    /// collection never leaves that behind.
    fn has_hole(&self, id: CommitId, links: Links) -> Result<bool> {
        for link in links.iter() {
            if !self.try_contains(link)? {
                return self.is_outside(id);
            }
        }
        Ok(false)
    }

    /// Makes commit `id`, whose file in the trash is about to be deleted and has this `time`, keep it: if it is
    /// in packs that say that it is older, it gets a file with that time. (Only for who holds `gc.lock`.)
    pub(super) fn keep_time(&self, id: CommitId, time: SystemTime) -> Result<()> {
        let path = self.object_path(id);
        let packs = self.packs_with(id)?;
        let latest = packs.copies_outside(id).map(|(_, at)| at.time()).max();
        if latest.is_none_or(|latest| latest >= time) || path.is_file() {
            return Ok(());
        }
        let bytes = match self.read_checked(id) {
            // Whoever needs it says so. As garbage, it goes like all the other garbage.
            Err(Error::InvalidFormat(_)) => return Ok(()),
            bytes => bytes?,
        };
        let links = links_in(id, &bytes)?;
        let written = self.make_fan_out(&path)?;
        let written =
            written.and_then(|()| self.try_write_new(&path, links, &bytes, true, Some(time)));
        match written {
            Err(Unwritten {
                error: Error::CommitNotFound(_),
                ..
            }) if self.has_hole(id, links)? => Ok(()),
            written => written.map_err(|e| e.error),
        }
    }

    /// Reads object `id` with `read`, in the order of [`Copies::search`]. If a copy cannot be read, another
    /// one can be as good.
    fn find_object<T>(
        &self,
        id: CommitId,
        copies: Copies<'_>,
        read: impl Fn(Stored<'_>) -> Result<Option<T>>,
    ) -> Result<T> {
        let mut failed = None;
        let found = copies.search(|copy, _trash| {
            #[cfg(test)]
            if !_trash && matches!(copy, Stored::File(_)) {
                super::tests::step("find");
            }
            read(copy).unwrap_or_else(|e| {
                failed.get_or_insert(e);
                None
            })
        })?;
        found.ok_or_else(|| failed.unwrap_or_else(|| self.not_stored(id)))
    }

    /// The bytes of object `id`, checked against the ID.
    pub(super) fn read_checked(&self, id: CommitId) -> Result<Vec<u8>> {
        self.find_object(id, Copies::new(self, id).any(), |copy| {
            let bytes = unless_gone(copy.path(), copy.read())?;
            if bytes.as_ref().is_some_and(|bytes| sha256(bytes) != id.0) {
                return Err(invalid(format!(
                    "commit object {id} is corrupted (its content does not match its ID)"
                )));
            }
            Ok(bytes)
        })
    }

    fn read_object(&self, id: CommitId) -> Result<(Vec<u8>, Object)> {
        let bytes = self.read_checked(id)?;
        let object = decode_object(&bytes)?;
        Ok((bytes, object))
    }

    /// Looks for packs that others have written since. Every walk with [`Repository::links_of`] begins with
    /// this, because that compares only with the packs that the handle knows.
    pub(super) fn begin_walk(&self) {
        if self.current_packs().is_err() {
            self.forget_packs();
        }
    }

    /// The links of stored commit `id`, read from the object's header alone (objects are
    /// checked when they are stored, and again whenever they are read in full).
    pub(super) fn links_of(&self, id: CommitId) -> Result<Links> {
        let links = self.find_object(id, Copies::new(self, id), |copy| {
            let header = unless_gone(copy.path(), copy.read_header())?;
            header.map(|header| links_in(id, &header)).transpose()
        })?;
        self.agreed(id, links)
    }

    /// `links`, which the header of one copy of commit `id` gives, unless that of another copy in a pack gives
    /// others: then one of them is damaged, and an intact copy says which. It also does if the packs cannot be
    /// read.
    fn agreed(&self, id: CommitId, links: Links) -> Result<Links> {
        let Ok(packs) = self.packs_at_hand() else {
            return links_in(id, &self.read_checked(id)?);
        };
        let agrees = |(pack, at): (&Pack, _)| {
            let header = pack.read_header(at).ok();
            let other = header.and_then(|header| links_in(id, &header).ok());
            other.is_none_or(|other| other == links)
        };
        if packs.copies(id).all(agrees) {
            return Ok(links);
        }
        links_in(id, &self.read_checked(id)?)
    }

    /// Writes object `id` and returns once it is durable. `CommitNotFound` if a commit it links
    /// to is not stored.
    fn write_object(&self, id: CommitId, links: Links, bytes: &[u8]) -> Result<()> {
        let path = self.object_path(id);
        let dir = path.parent().expect("objects live in a directory");
        if path.is_file() {
            // Another writer got there first and may not have synced it yet.
            return sync_dir(dir);
        }
        if self.is_packed(id)? {
            return sync_dir(&self.packs_dir());
        }
        self.write_new(id, links, bytes)
    }

    /// [`Repository::write_object`] for one that was not there a moment ago.
    fn write_new(&self, id: CommitId, links: Links, bytes: &[u8]) -> Result<()> {
        let path = self.object_path(id);
        let written = self.make_fan_out(&path)?;
        let written = written.and_then(|()| self.try_write_new(&path, links, bytes, true, None));
        written.map_err(|e| e.error)
    }

    /// Makes the directory for the object file `path`. The outer error is that of a repository that has gone.
    fn make_fan_out(&self, path: &Path) -> Result<std::result::Result<(), Unwritten>> {
        let dir = path.parent().expect("objects live in a directory");
        if let Err((at, e)) = try_create_dirs(dir, &self.root.join("objects")) {
            self.check()?;
            return Ok(Err(Unwritten::new(at, e)));
        }
        Ok(Ok(()))
    }

    /// Stores `objects`, of each of which `of` gives the ID and links and `bytes` the content, and returns once
    /// they are durable. Each comes after those among them that it links to.
    /// `CommitNotFound` if a commit that one links to is neither stored nor before it.
    fn store_in_order<T>(
        &self,
        objects: &[T],
        of: impl Fn(&T) -> (CommitId, Links),
        bytes: impl Fn(&T) -> Cow<'_, [u8]>,
    ) -> Result<()> {
        let ready = || self.require_links(objects.iter().map(|object| Ok(of(object))));
        let alone = |object: &T, bytes: &[u8]| {
            let (id, links) = of(object);
            self.write_object(id, links, bytes)
        };
        let id = |object: &T| of(object).0;
        if self.store_together(objects, id, |object| Ok(bytes(object)), ready, alone)? {
            self.join_packs();
        }
        Ok(())
    }

    /// Stores `objects`: many of them in a new pack (`true`), once `ready` allows it, and few of them each by
    /// itself, with `alone`. Many are stored like few if this user may not write packs: here they only save
    /// time.
    pub(super) fn store_together<T>(
        &self,
        objects: &[T],
        id: impl Fn(&T) -> CommitId,
        bytes: impl Fn(&T) -> Result<Cow<'_, [u8]>>,
        ready: impl Fn() -> Result<()>,
        alone: impl Fn(&T, &[u8]) -> Result<()>,
    ) -> Result<bool> {
        #[cfg(not(test))]
        let from = PACKED_AT_ONCE;
        #[cfg(test)]
        let from = super::tests::PACKED_FROM.get().unwrap_or(PACKED_AT_ONCE);
        if objects.len() >= from {
            let write = |pack: &mut PackWriter<'_>| {
                let mut objects = objects.iter();
                objects.try_for_each(|object| pack.put(id(object), None, &bytes(object)?))
            };
            match self.write_pack(ready, write) {
                Err(e) if e.is_denied() => {}
                written => return written.map_err(|e| e.error),
            }
        }
        for object in objects {
            cancel::check();
            alone(object, &bytes(object)?)?;
        }
        Ok(false)
    }

    fn try_write_new(
        &self,
        path: &Path,
        links: Links,
        bytes: &[u8],
        keep_existing: bool,
        time: Option<SystemTime>,
    ) -> std::result::Result<(), Unwritten> {
        let ready = || links.iter().try_for_each(|link| self.require(link));
        let written = try_write_atomic(path, bytes, keep_existing, time, ready, || Ok(()))?;
        match written {
            true => Ok(()),
            false => Err(Unwritten::new(path, io::ErrorKind::IsADirectory.into())),
        }
    }

    pub(super) fn loaded(&self) -> MutexGuard<'_, HashMap<CommitId, Remembered>> {
        self.loaded.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Remembers what it can of `snapshot`'s history (all of it identified), and returns the
    /// remembered version of its tip.
    ///
    /// A handle keeps one version per commit, and so one lineage per history. The versions that it
    /// loads have to fit together: every commit that one contains loads as a version that it
    /// contains. So a version is remembered only if its parent is, as itself, and the commit that
    /// it merged is remembered as a version that it contains. If `snapshot` reaches a commit
    /// through another version than the one remembered (a history built independently, with equal
    /// commits), what follows on it is left out, `load` rebuilds it on the remembered one, and
    /// `None` is returned (unless the tip's commit is remembered).
    pub(crate) fn remember(&self, snapshot: &Snapshot) -> Option<Remembered> {
        let _finish = Aside::new();
        let tip = &snapshot.inner.meta;
        let mut loaded = self.loaded();
        let new = contained_until(tip, |v| loaded.contains_key(&known_id(v)));
        // `snapshot` can contain two versions of one commit: then its own line comes first.
        let mut line = HashMap::new();
        let mut next = Some(tip);
        while let Some(version) = next
            && !loaded.contains_key(&known_id(version))
        {
            line.insert(known_id(version), version.seq);
            next = version.parent.as_ref();
        }
        // Every version comes before those it links to.
        for version in new.into_iter().rev() {
            let id = known_id(version);
            let as_itself = |link: &Arc<VersionMeta>| {
                let known = loaded.get(&known_id(link));
                known.is_some_and(|(_, known)| Arc::ptr_eq(known, link))
            };
            let within = |link: &Arc<VersionMeta>| {
                let known = loaded.get(&known_id(link));
                known.is_some_and(|(_, known)| contained(version, known.id()).is_some())
            };
            let fits = version.parent.as_ref().is_none_or(as_itself)
                && (version.merged.as_ref()).is_none_or(|link| as_itself(link) || within(link))
                && line.get(&id).is_none_or(|&seq| seq == version.seq);
            if fits && let Entry::Vacant(free) = loaded.entry(id) {
                free.insert((snapshot.clone(), version.clone()));
            }
        }
        loaded.get(&known_id(tip)).cloned()
    }

    /// How many versions are remembered.
    pub(crate) fn remembered(&self) -> usize {
        self.loaded().len()
    }

    /// Forgets the remembered versions (see the type documentation), releasing their memory. What is
    /// loaded afterwards need not belong together with what was loaded before, or with what a load
    /// returns that was running meanwhile. What it knows of packs goes, too: it is read again when it is needed.
    pub fn forget(&self) {
        self.loaded().clear();
        self.forget_packs();
    }

    /// Stores the commits of `snapshot`'s history that are not stored yet, those of the versions
    /// merged into it included (each after the commits it builds on), and returns its commit ID. What a
    /// stored commit builds on is taken to be stored, too, so a file that the disk has lost or damaged
    /// further back stays as it is: [`Repository::repair_from`] puts it back.
    /// After the commit IDs are known, this takes time for the commits that the repository lacks and
    /// for those that this handle does not remember yet, but not for the rest of the history. No ref
    /// reaches the commit yet: [`Repository::gc`] keeps it for its minimum age, counted from now.
    pub fn store(&self, snapshot: &Snapshot) -> Result<CommitId> {
        let id = snapshot.commit_id();
        // A garbage collection may remove the stored commits that the new ones build on.
        let collected = |e: &Error| matches!(e, Error::CommitNotFound(_));
        again(collected, || {
            Ok::<_, Error>(match self.store_missing(snapshot, id)? {
                true => Ok(()),
                false => Err(self.not_stored(id)),
            })
        })?;
        self.remember(snapshot);
        Ok(id)
    }

    /// One attempt of [`Repository::store`]; `false` if a commit was removed meanwhile.
    fn store_missing(&self, snapshot: &Snapshot, id: CommitId) -> Result<bool> {
        let stored = self.store_what_is_missing(snapshot, id);
        self.pack_for_a_test();
        stored
    }

    fn store_what_is_missing(&self, snapshot: &Snapshot, id: CommitId) -> Result<bool> {
        // Every version comes before those it links to.
        // (A pack that others make or delete meanwhile does no harm: a commit is stored twice then, or what
        // links to it is not stored without it.)
        let packs = self.current_packs()?;
        let is_there = |id| self.trashed(id, Some(&packs)).is_ok_and(|t| t.is_some());
        let missing = contained_until(&snapshot.inner.meta, |meta| is_there(known_id(meta)));
        if missing.is_empty() {
            return self.touch(id);
        }
        let missing: Vec<_> = missing.into_iter().rev().collect();
        let stored = self.store_in_order(
            &missing,
            |meta| (known_id(meta), known_links(meta)),
            |meta| Cow::Owned(encode_object(snapshot, meta)),
        );
        match stored {
            Err(Error::CommitNotFound(_)) => Ok(false),
            stored => stored.map(|()| true),
        }
    }

    /// The version `id` as a snapshot. A handle keeps one lineage per history: a version
    /// remembered by this handle (stored or loaded through it), or one sharing a stored commit
    /// with a remembered version, belongs to the remembered lineage (its newer commits are
    /// rebuilt on it); otherwise the history is rebuilt from its root object as a new lineage.
    /// Merges know again which version they merged, so [`crate::revert`] can undo a commit that
    /// a merge brought in: load it through the same handle to get its version ID.
    /// Only the objects of the commits not remembered are read: every object read is checked
    /// against its ID, and every rebuilt commit must reproduce it, but a remembered version is
    /// returned from memory without touching the disk. To check what is stored, load through a
    /// fresh handle or after [`Repository::forget`]. `CommitNotFound` if `id` is not stored,
    /// `InvalidFormat` for a corrupted repository.
    pub fn load(&self, id: CommitId) -> Result<Snapshot> {
        let (snapshot, version) = self.version(id)?;
        Ok(snapshot.rewind(&version))
    }

    /// [`Repository::load`] for a commit that nobody may ever need again: it is not remembered, so its memory
    /// is gone with the snapshot.
    pub(crate) fn load_aside(&self, id: CommitId) -> Result<Snapshot> {
        let mut read = HashMap::new();
        loop {
            let known = self.loaded().get(&id).cloned();
            if let Some((snapshot, version)) = known {
                return Ok(snapshot.rewind(&version));
            }
            if let Some(tip) = self.rebuild(id, &mut read)? {
                return Ok(tip);
            }
        }
    }

    /// The remembered version of commit `id`; if there is none, it is rebuilt first.
    pub(super) fn version(&self, id: CommitId) -> Result<Remembered> {
        // Objects never change, so an attempt goes on with what those before it have read, however
        // often other threads change what is remembered.
        let mut objects = HashMap::new();
        loop {
            let known = self.loaded().get(&id).cloned();
            if let Some(version) = known {
                return Ok(version);
            }
            // A concurrent load may have remembered another lineage of this history meanwhile:
            // that lineage wins, and the history is rebuilt again on it.
            if let Some(tip) = self.rebuild(id, &mut objects)?
                && let Some(version) = self.remember(&tip)
            {
                return Ok(version);
            }
        }
    }

    /// Rebuilds the history of `id` from its objects, back to its root or to the remembered
    /// versions that it builds on, whose lineage it continues. It adds the objects that are missing
    /// in `objects` and takes out those it makes versions of. `None` if this handle has forgotten
    /// versions meanwhile, or remembers `id`: then the caller looks again.
    fn rebuild(
        &self,
        id: CommitId,
        objects: &mut HashMap<CommitId, Object>,
    ) -> Result<Option<Snapshot>> {
        let read = |c| {
            if self.loaded().contains_key(&c) {
                return Ok(None);
            }
            let object = match objects.entry(c) {
                Entry::Occupied(object) => object.into_mut(),
                Entry::Vacant(free) => {
                    #[cfg(test)]
                    super::tests::step("load: read");
                    free.insert(self.read_object(c)?.1)
                }
            };
            Ok(Some(object.links))
        };
        oldest_first(&[id], read, cyclic)?;
        // Other threads may have changed what is remembered since. Looked up together, versions of
        // one history belong together.
        let mut known: HashMap<CommitId, Remembered> = HashMap::new();
        let mut forgotten = false;
        let order = {
            let _aside = Aside::new(); // Nothing stops this while it holds the lock.
            let loaded = self.loaded();
            let links = |c| {
                if let Some(version) = loaded.get(&c) {
                    known.insert(c, version.clone());
                    return Ok(None);
                }
                let object = objects.get(&c);
                forgotten |= object.is_none();
                Ok(object.map(|o| o.links))
            };
            oldest_first(&[id], links, cyclic)?
        };
        if forgotten {
            return Ok(None);
        }

        // A merge joins versions that share an ancestor, so all lines of descent begin at one root.
        let read = || order.iter().map(|c| &objects[c]);
        let roots = read().filter(|o| o.links.parent.is_none());
        let one_root = match roots.count() {
            0 => have_one_root(known.values().map(|(_, version)| version)),
            roots => roots == 1 && known.is_empty(),
        };
        if !one_root {
            return Err(invalid(format!(
                "the history of commit {id} begins with more than one root"
            )));
        }

        // The versions that commits are made on: remembered ones, and those that are made here.
        let mut bases = Bases::new(read().flat_map(|o| o.links.iter()));
        let mut rewound = Rewound::default();
        let mut take = |bases: &mut Bases<CommitId>, id| {
            if let Some((snapshot, version)) = known.get(&id)
                && !bases.has(id)
            {
                bases.add(id, &rewound.version(snapshot, version));
            }
            bases.take(id)
        };
        // Next to versions that were loaded before, the others get places between them.
        let mut after = (!known.is_empty()).then_some(0);
        let mut tip = None;
        for c in order {
            let object = objects
                .remove(&c)
                .expect("every commit in the order was read");
            let parent = object.links.parent.map(|p| take(&mut bases, p));
            let merged = object.links.merged.map(|m| take(&mut bases, m));
            let version = remake(c, object, parent, merged, after)?;
            after = after.map(|_| version.meta().order);
            bases.add(c, &version);
            tip = Some(version);
        }
        Ok(tip)
    }

    fn read_commit_info(&self, id: CommitId) -> Result<(Links, CommitInfo)> {
        let (_, object) = self.read_object(id)?;
        let Links { parent, merged } = object.links;
        let info = CommitInfo {
            id,
            parent,
            merged,
            message: object.message,
            timestamp: object.timestamp,
        };
        Ok((object.links, info))
    }

    /// The commits of `id`'s history, oldest first: every commit once and after those it builds
    /// on. For a merge that is the history of its parent, then what the merge brought in, then the
    /// merge; [`CommitInfo::merged`] names the version it merged. Reads and checks every object.
    pub fn log(&self, id: CommitId) -> Result<Vec<CommitInfo>> {
        let mut found = HashMap::new();
        let read = |c| {
            let (links, info) = self.read_commit_info(c)?;
            found.insert(c, info);
            Ok(Some(links))
        };
        let order = oldest_first(&[id], read, cyclic)?;
        Ok(order.iter().filter_map(|c| found.remove(c)).collect())
    }

    /// Up to `limit` commits starting at `id`, newest first: nearest by number of links,
    /// visiting the parent before the version merged, each commit once. Unlike [`Self::log`],
    /// reads and checks only the commits listed (none for a limit of zero).
    pub fn log_limited(&self, id: CommitId, limit: usize) -> Result<Vec<CommitInfo>> {
        self.log_page(id, limit, None)
    }

    /// Like [`Self::log_limited`], but resume after `after` in the same breadth-first order.
    /// Reads only headers through that commit. An ID outside the history is an invalid argument.
    pub fn log_page(
        &self,
        id: CommitId,
        limit: usize,
        after: Option<CommitId>,
    ) -> Result<Vec<CommitInfo>> {
        if after.is_some() {
            self.begin_walk();
        }
        let mut commits = Vec::new();
        walk_page(&[id], limit, after, |c, skip| {
            if skip {
                return self.links_of(c);
            }
            let (links, info) = self.read_commit_info(c)?;
            commits.push(info);
            Ok(links)
        })?;
        Ok(commits)
    }

    /// Whether the history of commit `descendant` holds commit `ancestor` (both stored): whether
    /// they are the same, or the parents and the versions merged lead from one to the other. So
    /// a merge holds what it merged, although [`Snapshot::is_ancestor_of`] knows only the line of
    /// parents.
    ///
    /// Reads object headers, the nearest commits first and each once, until `ancestor` is found.
    /// Needs constant space down to the first merge. `InvalidFormat` if corrupted headers lead
    /// round in circles.
    pub fn is_ancestor(&self, ancestor: CommitId, descendant: CommitId) -> Result<bool> {
        if !self.try_contains(ancestor)? {
            return Err(self.not_stored(ancestor));
        }
        self.begin_walk();
        let mut walk = Walk::default();
        let mut cur = descendant;
        let links = loop {
            if cur == ancestor {
                return Ok(true);
            }
            walk.visit(cur)?;
            match self.links_of(cur)? {
                Links {
                    parent: Some(parent),
                    merged: None,
                } => cur = parent,
                Links { parent: None, .. } => return Ok(false),
                links => break links,
            }
        };
        // `cur` is a merge.
        let mut found = HashMap::from([(cur, links)]);
        let mut next: VecDeque<CommitId> = links.iter().collect();
        while let Some(c) = next.pop_front() {
            if c == ancestor {
                return Ok(true);
            }
            if let Entry::Vacant(new) = found.entry(c) {
                next.extend(new.insert(self.links_of(c)?).iter());
            }
        }
        // That two ways lead to one commit is normal now, so circles need another look.
        oldest_first(&[cur], |c| Ok(found.get(&c).copied()), cyclic)?;
        Ok(false)
    }

    /// Stores a commit object received from elsewhere after checking it: its content must hash
    /// to `id`, decode as a commit object, and the commits it links to (whose presence implies
    /// that of their histories) must already be stored. An object that is there counts as stored now.
    pub(crate) fn receive_object(&self, id: CommitId, bytes: &[u8]) -> Result<()> {
        if self.touch(id)? {
            return Ok(());
        }
        let links = verify_object(id, bytes)?;
        self.write_object(id, links, bytes)
    }

    /// [`Repository::receive_object`] for each of `objects`; what one links to is stored or earlier in
    /// the list. If they are many, they are stored together or not at all.
    pub(crate) fn receive_objects<B: AsRef<[u8]>>(&self, objects: &[(CommitId, B)]) -> Result<()> {
        let received = self.write_received(objects);
        self.pack_for_a_test();
        received
    }

    fn write_received<B: AsRef<[u8]>>(&self, objects: &[(CommitId, B)]) -> Result<()> {
        if let [(id, bytes)] = objects {
            return self.receive_object(*id, bytes.as_ref());
        }
        let ids: Vec<CommitId> = objects.iter().map(|(id, _)| *id).collect();
        let mut there = self.contains_all(&ids)?;
        let mut turns = Turns::new();
        loop {
            let written = self.write_received_beside(objects, &there);
            if !matches!(written, Err(Error::CommitNotFound(_))) || !turns.again() {
                return written;
            }
            // Unless a collection has deleted one that was there, something is missing that is none of them.
            let now = self.contains_all(&ids)?;
            if there.iter().zip(&now).all(|(there, now)| there <= now) {
                return written;
            }
            there = now;
        }
    }

    /// Stores those of `objects` that are not `there`, and makes sure that the others stay.
    fn write_received_beside<B: AsRef<[u8]>>(
        &self,
        objects: &[(CommitId, B)],
        there: &[bool],
    ) -> Result<()> {
        let objects = || objects.iter().map(|(id, bytes)| (*id, bytes.as_ref()));
        let mut checked = Vec::with_capacity(there.len());
        for ((id, bytes), &there) in objects().zip(there) {
            poll();
            // (Nobody has to send again, and intact, what is there.)
            checked.push(match verify_object(id, bytes) {
                Err(_) if there => None,
                links => Some(links?),
            });
        }
        // What one of them links to is as young as that one, so only the others have to become young. For
        // each of those in a pack, that takes a file.
        let linked: HashSet<CommitId> = checked.iter().flatten().flat_map(|l| l.iter()).collect();
        let mut new = Vec::new();
        for (((id, bytes), &there), links) in objects().zip(there).zip(checked) {
            poll();
            let stays = there
                && match linked.contains(&id) {
                    true => self.secure(id)?,
                    false => self.touch(id)?,
                };
            if !stays {
                let links = links.map_or_else(|| verify_object(id, bytes), Ok)?;
                new.push((id, links, bytes));
            }
        }
        #[cfg(test)]
        super::tests::step("receive: looked");
        self.store_in_order(
            &new,
            |&(id, links, _)| (id, links),
            |&(_, _, bytes)| Cow::Borrowed(bytes),
        )
    }

    /// The stored bytes of commit object `id`, checked against the ID.
    pub(crate) fn object_bytes(&self, id: CommitId) -> Result<Vec<u8>> {
        Ok(self.read_object(id)?.0)
    }
}

/// What was read of the file at `path`, or `None` if it is not there (any more).
pub(super) fn unless_gone<T>(path: &Path, read: io::Result<T>) -> Result<Option<T>> {
    match read {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        read => read.map(Some).map_err(|e| io_error(path, e)),
    }
}

pub(super) fn cyclic(id: CommitId) -> Error {
    invalid(format!(
        "the history of commit {id} leads back to it: an object header is corrupted"
    ))
}

/// The histories of `starts` in an order in which they can be made or stored: every commit once and
/// after those it links to, first the history of its parent and then that of the version it
/// merged. `links` tells what a commit links to, or `None` for one that is left out, with what
/// only it leads to. If commits lead round in circles, `circle` makes the error out of one of them.
pub(super) fn oldest_first(
    starts: &[CommitId],
    mut links: impl FnMut(CommitId) -> Result<Option<Links>>,
    circle: impl Fn(CommitId) -> Error,
) -> Result<Vec<CommitId>> {
    let mut order = Vec::new();
    // The commits visited, and whether they are in the order already.
    let mut visited: HashMap<CommitId, bool> = HashMap::new();
    let mut stack: Vec<CommitId> = starts.iter().rev().copied().collect();
    while let Some(&c) = stack.last() {
        poll();
        if let Some(done) = visited.get_mut(&c) {
            stack.pop();
            if !std::mem::replace(done, true) {
                order.push(c);
            }
            continue;
        }
        let Some(links) = links(c)? else {
            stack.pop();
            continue;
        };
        visited.insert(c, false);
        for link in links.iter().rev() {
            match visited.get(&link) {
                None => stack.push(link),
                Some(true) => {}
                // Not done: `link` is what this walk along its history came from.
                Some(false) => return Err(circle(link)),
            }
        }
    }
    Ok(order)
}

/// Notices when a walk from parent to parent goes round in circles. Commit IDs rule that out,
/// because each one is a hash over the parent's, but the walk reads headers without checking them.
/// Brent's algorithm: compares every commit with a mark that moves forward at doubling distances,
/// so it needs constant space and at most three times the steps to the end of the first round.
#[derive(Default)]
struct Walk {
    mark: Option<CommitId>,
    steps: u64,
    limit: u64,
}

impl Walk {
    fn visit(&mut self, id: CommitId) -> Result<()> {
        if self.mark == Some(id) {
            return Err(cyclic(id));
        }
        if self.steps == self.limit {
            self.mark = Some(id);
            self.steps = 0;
            self.limit = (2 * self.limit).max(1);
        }
        self.steps += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use crate::graph::Graph;
    use std::fs;
    use std::time::{Duration, Instant};

    /// What cannot be renewed is read, and only a missing right is no error then.
    #[cfg(unix)]
    #[test]
    fn a_commit_that_may_not_be_touched_is_checked() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("untouchable");
        let repo = Repository::init(&tmp.0).unwrap();
        let (root, _) = two_commits();
        repo.store(&root).unwrap();
        let path = repo.object_path(root.commit_id());
        let dir = path.parent().unwrap();
        let object = fs::read(&path).unwrap();
        let mode = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(&path, 0o444);
        if OpenOptions::new().write(true).open(&path).is_ok() {
            return; // A superuser may do everything.
        }
        mode(dir, 0o555);
        let without_the_right = repo.store(&root);
        mode(&path, 0o644);
        fs::write(&path, &object[1..]).unwrap();
        mode(&path, 0o444);
        let damaged = repo.store(&root);
        mode(dir, 0o755);
        assert_eq!(without_the_right.unwrap(), root.commit_id());
        assert!(
            matches!(damaged, Err(Error::InvalidFormat(_))),
            "{damaged:?}"
        );
    }

    /// Object files never change, so some mark them read-only.
    #[test]
    fn a_commit_whose_file_is_read_only_costs_no_time() {
        let tmp = TempDir::new("read-only");
        let repo = Repository::init(&tmp.0).unwrap();
        let (root, child) = two_commits();
        repo.publish("main", &root, None).unwrap();
        let path = repo.object_path(root.commit_id());
        let old = SystemTime::now() - Duration::from_secs(7200);
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(old).unwrap();
        drop(file);
        let writable = fs::metadata(&path).unwrap().permissions();
        let mut permissions = writable.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let begun = Instant::now();
        repo.store(&root).unwrap();
        repo.publish("main", &child, Some(root.commit_id()))
            .unwrap();
        let elapsed = begun.elapsed();
        fs::set_permissions(&path, writable).unwrap();
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
        assert!(fs::metadata(&path).unwrap().modified().unwrap() > old);
    }

    /// What is not there is looked for in the packs that the caller has listed.
    #[test]
    fn commits_that_are_missing_cost_no_lists_of_the_packs() {
        use super::super::PackOptions;
        use super::super::tests::LISTS;
        for packed in [false, true] {
            let tmp = TempDir::new("lists");
            let repo = Repository::init(&tmp.0).unwrap();
            let (root, child) = two_commits();
            repo.publish("main", &child, None).unwrap();
            if packed {
                repo.pack(&PackOptions::new().with_min_age(Duration::ZERO))
                    .unwrap();
            }
            let mut ids: Vec<CommitId> = (0..100).map(commit).collect();
            ids.push(root.commit_id());
            let before = LISTS.get();
            let there = repo.contains_all(&ids).unwrap();
            let lists = LISTS.get() - before;
            assert_eq!(there.iter().position(|there| *there), Some(100));
            assert!(lists <= 3, "{lists} lists, packed: {packed}");
        }
    }

    #[test]
    fn a_handle_that_forgets_frees_what_it_knows_of_packs() {
        use super::super::PackOptions;
        let tmp = TempDir::new("forgets-packs");
        let repo = Repository::init(&tmp.0).unwrap();
        let (_, child) = two_commits();
        repo.publish("main", &child, None).unwrap();
        repo.pack(&PackOptions::new().with_min_age(Duration::ZERO))
            .unwrap();
        repo.forget();
        repo.load(child.commit_id()).unwrap();
        let known = Arc::downgrade(&repo.packs_at_hand().unwrap());
        assert!(known.upgrade().is_some());
        repo.forget();
        assert!(known.upgrade().is_none());
        assert_eq!(
            repo.load(child.commit_id()).unwrap().commit_id(),
            child.commit_id()
        );
    }

    /// Merges of merges of merges: the order is found without recursion.
    #[test]
    fn long_histories_are_ordered_on_a_small_stack() {
        let n = 200_000u64;
        let order = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(move || {
                let numbers: HashMap<CommitId, u64> = (0..=n).map(|k| (commit(k), k)).collect();
                let read = |c: CommitId| {
                    Ok(Some(match numbers[&c] {
                        0 => links(None, None),
                        k => links(Some(commit(0)), Some(commit(k - 1))),
                    }))
                };
                oldest_first(&[commit(n)], read, cyclic).unwrap()
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(order.into_iter().eq((0..=n).map(commit)));
    }

    /// Whenever this load reads an object, the handle forgets everything or remembers a part of the
    /// history again, as other threads can make it do. No object is read twice, so the load ends.
    #[test]
    fn a_load_ends_whatever_its_handle_remembers_meanwhile() {
        let tmp = TempDir::new("restless");
        let repo = Repository::init(tmp.0.join("r")).unwrap();
        let mut main = Graph::directed().commit("root");
        let mut sides = Vec::new();
        for _ in 0..4 {
            sides.push(main.branch().commit("side"));
            let ours = main.branch().commit("main");
            main = crate::merge(&ours, sides.last().unwrap(), "merge").unwrap();
        }
        let id = repo.store(&main).unwrap();
        for side in sides {
            let handle = Arc::new(Repository::open(repo.path()).unwrap());
            let restless = handle.clone();
            let mut read = 0;
            let hook = move |at: &str| {
                if at == "find" {
                    return;
                }
                assert_eq!(at, "load: read");
                read += 1;
                assert!(read <= 1 + 4 * 3, "an object is read twice");
                match read % 2 {
                    0 => restless.forget(),
                    _ => assert!(restless.remember(&side).is_some()),
                }
            };
            let loaded = interleaved(hook, || handle.load(id)).unwrap();
            assert_eq!(loaded.commit_id(), id);
        }
    }

    /// Every version of one line merges a version of another one that is as long, and older: it was
    /// loaded before.
    #[test]
    fn the_work_for_merges_follows_their_number() {
        use crate::graph::work::{LINKS_FOLLOWED, take};
        use crate::version::VERSIONS_SEARCHED;

        for n in [50, 200] {
            let mut line = vec![Graph::directed().commit("root")];
            for i in 0..n {
                line.push(line[i].branch().commit("next"));
            }
            let merge =
                |ours: Snapshot, theirs: &Snapshot| crate::merge(&ours, theirs, "").unwrap();
            let tip = line[1..].iter().fold(line[0].clone(), merge);

            let tmp = TempDir::new("merge-work");
            let repo = Repository::init(tmp.0.join("r")).unwrap();
            take(&VERSIONS_SEARCHED);
            let id = repo.store(&tip).unwrap();
            let searched = take(&VERSIONS_SEARCHED);
            assert!(searched <= 5 * n, "{searched} versions searched");

            let handle = Repository::open(repo.path()).unwrap();
            handle.load(line[n].commit_id()).unwrap();
            let work = || take(&LINKS_FOLLOWED) + take(&VERSIONS_SEARCHED);
            work();
            let loaded = handle.load(id).unwrap();
            let work = work();
            assert!(work <= 13 * n, "{work} steps for {n} merges");
            assert_eq!(loaded.commit_id(), id);
        }
    }
}
