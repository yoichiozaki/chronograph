//! Who may use a server, and what may be pushed to it.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, PoisonError, TryLockError};

use super::connections::Shared;
use crate::error::Result;
use crate::graph::Snapshot;
use crate::repo::{CommitId, sha256};

#[cfg(doc)]
use crate::{Error, RemoteRepository, Repository, RepositoryServer};

/// So many checks leave in memory what they have loaded, or one for each thousand versions there if that is
/// more: to clear it takes time for each version.
pub(in crate::remote) const CHECKS_KEPT: usize = 16;
/// How many nodes and edges the versions have in all that a server keeps for the next checks.
pub(in crate::remote) const MAX_KEPT: usize = if cfg!(test) { 8 } else { 10_000_000 };

/// The digest by which the server recognizes the `Authorization` header that carries `token`.
/// Digests are compared instead of tokens, so that the time tells neither where a guess is wrong
/// nor how long the token is.
pub(in crate::remote) fn credential(token: &str) -> [u8; 32] {
    sha256(format!("Bearer {token}").as_bytes())
}

/// Compares in time independent of where the inputs differ.
pub(in crate::remote) fn same_secret(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// What a client pushes to a server, for the function of [`ServerOptions::with_check`]. A later version may
/// say more about it.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Push<'a> {
    /// The name of the ref.
    pub name: &'a str,
    /// What the ref holds (`None`: there is no such ref).
    pub held: Option<&'a Snapshot>,
    /// What the ref would hold.
    pub pushed: &'a Snapshot,
    /// The name of the token that the client has used, if it is one of [`ServerOptions::with_user`].
    pub user: Option<&'a str>,
}

type CheckFn = dyn Fn(&Push<'_>) -> std::result::Result<(), String> + Send + Sync;

/// The function of [`ServerOptions::with_check`]. Only the same one is equal.
#[derive(Clone)]
pub(super) struct Check(pub(super) Arc<CheckFn>);

impl PartialEq for Check {
    fn eq(&self, other: &Check) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Check {}

/// Who may use a [`RepositoryServer`] (see [`RepositoryServer::start_with`]), and what may be pushed to it
/// ([`ServerOptions::with_check`]).
///
/// | `token` | `read_token` | read | write |
/// |---|---|---|---|
/// | no | no | everybody | everybody |
/// | yes | no | with `token` | with `token` |
/// | yes | yes | with either | with `token` |
/// | no | yes | with `read_token` | nobody |
///
/// Each token of [`ServerOptions::with_user`] allows reading and writing, like `token`, and tells the check who
/// pushes.
///
/// ```
/// use chronograph_core::ServerOptions;
///
/// let options = ServerOptions::new().with_token("s3cret").with_read_token("public");
/// assert!(!format!("{options:?}").contains("s3cret"));
/// ```
#[derive(Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServerOptions {
    /// The token that allows reading and writing.
    pub token: Option<String>,
    /// A token that allows reading only.
    pub read_token: Option<String>,
    /// The tokens of [`ServerOptions::with_user`] by the names.
    pub(super) users: BTreeMap<String, String>,
    pub(super) check: Option<Check>,
}

impl fmt::Debug for ServerOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerOptions")
            .field("token", &self.token.as_ref().map(|_| "<hidden>"))
            .field("read_token", &self.read_token.as_ref().map(|_| "<hidden>"))
            .field("users", &self.users.keys())
            .field("check", &self.check.as_ref().map(|_| "<function>"))
            .finish()
    }
}

impl ServerOptions {
    /// No tokens: whoever can connect can read and write.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns these options with the token that allows reading and writing.
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }

    /// Returns these options with a token that allows reading only.
    pub fn with_read_token(mut self, token: impl Into<String>) -> Self {
        self.read_token = Some(token.into());
        self
    }

    /// Returns these options with a token of its own for `name`, which allows reading and writing. The check
    /// learns the name ([`Push::user`]); whoever uses the other tokens has none. Without the token of one user,
    /// a server that is started again locks out only that one. A second token for the same name replaces the
    /// first.
    pub fn with_user(mut self, name: impl Into<String>, token: impl Into<String>) -> Self {
        self.users.insert(name.into(), token.into());
        self
    }

    /// Returns these options with a function that is asked before a client moves a ref: it gets the [`Push`],
    /// with the name of the ref, what it holds, what it would hold, and who pushes. An `Err` leaves the ref
    /// where it is, and the client gets the text (up to 32 KiB of it) with [`Error::PushRejected`].
    ///
    /// The commits are stored by then, and stay until [`Repository::gc`] removes them. A push can bring
    /// several commits, of which `check` gets the last: the others are in its history. No lock is held
    /// meanwhile, so a check that takes long delays only its own push, and `check` runs on several threads at
    /// once. The ref moves only if it still holds what `check` has seen, otherwise `check` is asked again.
    /// If `check` panics, the ref stays, and the client learns only that the check failed.
    ///
    /// A client waits for the answer as long as its timeout ([`RemoteRepository::with_timeout`]), the
    /// time of the check included. If it gives up earlier, the server still finishes the check and moves the
    /// ref if it is accepted; another push tells what came of it.
    ///
    /// Only what comes through the server is checked, not what a [`Repository`] of the same directory does.
    ///
    /// The server loads the snapshots into its memory. It keeps those that the refs hold after a check, because the
    /// next push builds on them: then `held` is the version that `check` has accepted before, also for an index
    /// that `check` has made of it. Beyond ten million nodes and edges in all, it lets go of the refs that were checked
    /// longest ago, and loads them again when they are pushed to, as versions of another lineage. Nothing of what
    /// `check` has refused stays.
    ///
    /// ```
    /// use chronograph_core::{
    ///     Error, Graph, RemoteRepository, Repository, RepositoryServer, ServerOptions,
    /// };
    ///
    /// let dir = std::env::temp_dir().join(format!("chronograph-check-doc-{}", std::process::id()));
    /// let options = ServerOptions::new().with_check(|push| {
    ///     if push.name != "main" || push.pushed.node_count() <= 1 {
    ///         return Ok(());
    ///     }
    ///     Err("main takes only small graphs".into())
    /// });
    /// let origin = Repository::init(dir.join("origin"))?;
    /// let server = RepositoryServer::start_with(origin, "127.0.0.1:0", options)?;
    ///
    /// let local = Repository::init(dir.join("local"))?;
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b"])?;
    /// local.publish("main", &g.commit("v1"), None)?;
    /// let pushed = local.push(&RemoteRepository::new(&server.url())?, "main");
    /// assert!(matches!(pushed, Err(Error::PushRejected { reason, .. }) if reason.contains("small")));
    /// # server.stop();
    /// # std::fs::remove_dir_all(&dir).ok();
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn with_check(
        mut self,
        check: impl Fn(&Push<'_>) -> std::result::Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.check = Some(Check(Arc::new(check)));
        self
    }
}

/// What a request may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    Nothing,
    Read,
    Write,
}

/// What checks have left in the memory of a server.
#[derive(Default)]
pub(in crate::remote) struct Kept {
    /// What each ref held after its last check, the latest one at the end.
    pub(in crate::remote) tips: Vec<(String, Snapshot)>,
    /// How many checks there were since everything else was forgotten.
    checks: usize,
}

impl Shared {
    /// What the `Authorization` header of a request allows, and the name of the token in it. All tokens are
    /// always compared.
    pub(super) fn access(&self, authorization: Option<&str>) -> (Access, Option<&str>) {
        if self.token.is_none() && self.read_token.is_none() && self.users.is_empty() {
            return (Access::Write, None);
        }
        let given = sha256(authorization.unwrap_or("").as_bytes());
        let write = self.token.is_some_and(|t| same_secret(&given, &t));
        let read = self.read_token.is_some_and(|t| same_secret(&given, &t));
        let mut user = None;
        for (name, token) in &self.users {
            if same_secret(&given, token) {
                user = Some(name.as_str());
            }
        }
        let access = match (write || user.is_some(), read) {
            (true, _) => Access::Write,
            (false, true) => Access::Read,
            (false, false) => Access::Nothing,
        };
        (access, user)
    }

    /// The snapshots for a check: of the commit that the ref holds and of the one that is pushed, which is not
    /// remembered.
    pub(super) fn load(
        &self,
        held: Option<CommitId>,
        next: CommitId,
    ) -> Result<(Option<Snapshot>, Snapshot)> {
        let _shared = self.loading.read().unwrap_or_else(PoisonError::into_inner);
        let held = held.map(|held| self.repo.load(held)).transpose()?;
        Ok((held, self.repo.load_aside(next)?))
    }

    /// Remembers `tip`, which ref `name` held after a check, unless a later push has come first with what it holds
    /// now. From time to time, everything else is forgotten: how the
    /// versions before the tips were stored in memory, and the refs that are too much (see [`MAX_KEPT`]).
    pub(in crate::remote) fn settle(&self, name: &str, tip: Snapshot) {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let id = tip.commit_id();
        let overtaken = kept.tips.iter().any(|(other, last)| {
            let last = || last.commit_id();
            other == name && last() != id && self.repo.get_ref(name) == Ok(Some(last()))
        });
        if !overtaken {
            self.repo.remember(&tip);
            kept.tips.retain(|(other, _)| other != name);
            kept.tips.push((name.into(), tip));
        }
        kept.checks += 1;
        if kept.checks < CHECKS_KEPT.max(self.repo.remembered() / 1000) {
            return;
        }
        let _alone = match self.loading.try_write() {
            Ok(alone) => alone,
            Err(TryLockError::Poisoned(alone)) => alone.into_inner(),
            Err(TryLockError::WouldBlock) => return, // The next check does it.
        };
        let mut size = 0;
        let fitting = kept.tips.iter().rev().take_while(|(_, tip)| {
            size += tip.node_count() + tip.edge_count();
            size <= MAX_KEPT
        });
        let others = kept.tips.len() - fitting.count().max(1);
        kept.tips.drain(..others);
        self.repo.forget();
        for (_, tip) in &kept.tips {
            self.repo.remember(tip);
        }
        kept.checks = 0;
    }
}
