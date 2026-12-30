//! Every public function of [`Repository`], and the requests of others to a server of one, on repositories
//! with a hole: a commit in the middle of the history is lost, or one of its copies is damaged. What comes
//! out has to be the same with packs and without them, and as if nothing were damaged while there is one
//! intact copy. Everything that differs is in the table, with the reason.

#[path = "common/packs.rs"]
#[allow(dead_code)]
mod packs;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, UNIX_EPOCH};

use chronograph_core::{
    CommitId, CommitInfo, Error, GcOptions, Graph, Nodes, PackOptions, Push, RemoteRepository,
    Repository, RepositoryServer, ServerOptions, Snapshot, VerifyReport,
};

/// Far above what any call here takes: what does not end is found, and a busy machine is not.
const LIMIT: Duration = Duration::from_secs(60);

/// The commits: `main` is the line `a` to `c`, no ref reaches `g`, and `d` and `e` on it are stored only in
/// the other repository.
struct Commits {
    named: Vec<(&'static str, Snapshot)>,
}

impl Commits {
    fn new() -> Commits {
        let grow = |on: &Snapshot, name: &str| {
            let mut graph = on.branch();
            graph.add_node(name).unwrap();
            graph.commit(name)
        };
        let a = Graph::directed().commit("a");
        let b = grow(&a, "b");
        let c = grow(&b, "c");
        let d = grow(&c, "d");
        let e = grow(&d, "e");
        let g = grow(&a, "g");
        Commits {
            named: vec![("a", a), ("b", b), ("c", c), ("d", d), ("e", e), ("g", g)],
        }
    }

    fn get(&self, name: &str) -> &Snapshot {
        &self.named.iter().find(|named| named.0 == name).unwrap().1
    }

    /// `text` with the names of the commits for their IDs.
    fn name(&self, text: &str) -> String {
        self.named.iter().fold(text.to_owned(), |text, (name, s)| {
            text.replace(&s.commit_id().to_string(), name)
        })
    }

    fn names(&self, ids: impl IntoIterator<Item = CommitId>) -> String {
        let names = ids.into_iter().map(|id| self.name(&id.to_string()));
        // (What a call has made itself, like a squashed history.)
        let names = names.map(|name| if name.len() == 64 { "new".into() } else { name });
        names.collect::<Vec<_>>().join("")
    }
}

/// Where a copy of a commit is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    File,
    Pack,
    FileInTrash,
    PackInTrash,
}
use Place::*;

/// What is wrong with a copy.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Damage {
    /// Its last byte.
    End,
    /// The ID of its parent, so that it links to a commit that never was.
    Parent,
    Magic,
    /// A file or the whole pack is cut in the middle.
    Cut,
    Empty,
    /// There is a directory in the place of a file.
    Directory,
}

#[derive(Clone, Debug)]
struct State {
    /// Whether the other commits are in a pack.
    packs: bool,
    /// The commit that this is about.
    of: &'static str,
    damaged: Option<(Place, Damage)>,
    intact: Option<Place>,
    /// Whether the handles were open, and had read the packs, before the copies of that commit were there.
    open: bool,
}

struct Case {
    commits: Commits,
    dir: PathBuf,
    /// The repository with the hole. This handle has read nothing yet, unless the state says so.
    repo: Repository,
    /// Another handle like it, for the first server.
    served: Mutex<Option<Repository>>,
    /// An intact one, where `main` is at `e`.
    other: Repository,
}

fn copy_directory(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let (from, to) = (
            entry.as_ref().unwrap().path(),
            to.join(entry.unwrap().file_name()),
        );
        match from.is_dir() {
            true => copy_directory(&from, &to),
            false => drop(std::fs::copy(from, to).unwrap()),
        }
    }
}

/// Puts `objects` into files or packs of the repository at `root`. `whole` can still change a file.
fn put(
    root: &Path,
    place: Place,
    name: &str,
    objects: &[packs::Object],
    whole: impl Fn(Vec<u8>) -> Vec<u8>,
) {
    if matches!(place, Pack | PackInTrash) {
        let end = if place == Pack { "pack" } else { "pack.trash" };
        let path = root.join("packs").join(format!("{name:0>32}.{end}"));
        std::fs::write(path, whole(packs::write(objects))).unwrap();
        return;
    }
    for object in objects {
        let mut path = packs::object_file(root, object.id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if place == FileInTrash {
            path.set_extension("trash");
        }
        std::fs::write(&path, whole(object.bytes.clone())).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_nanos(object.time))
            .unwrap();
    }
}

/// Makes the repository of `state` at `root`.
fn make(commits: &Commits, state: &State, root: &Path) {
    let repo = Repository::init(root).unwrap();
    repo.publish("main", commits.get("c"), None).unwrap();
    repo.publish("side", commits.get("a"), None).unwrap();
    repo.store(commits.get("g")).unwrap();
    let now = UNIX_EPOCH.elapsed().unwrap().as_nanos() as u64;
    let object = |name: &str| {
        let id = commits.get(name).commit_id();
        let bytes = packs::object(root, id).unwrap();
        // Two hours old.
        packs::Object {
            id,
            time: now - 7_200_000_000_000,
            bytes,
        }
    };
    let [a, b, c, g] = ["a", "b", "c", "g"].map(object);
    if state.packs {
        // (The marker of a repository with packs.)
        repo.pack(&PackOptions::new().with_min_age(Duration::ZERO))
            .unwrap();
        std::fs::remove_dir_all(root.join("packs")).unwrap();
        std::fs::create_dir(root.join("packs")).unwrap();
    }
    std::fs::remove_dir_all(root.join("objects")).unwrap();
    std::fs::create_dir(root.join("objects")).unwrap();
    let whole = |bytes| bytes;
    put(root, File, "", &[g], whole);
    let parent = a.id;
    let (of, rest) = match state.of {
        "b" => (b, vec![a, c]),
        _ => (c, vec![a, b.clone()]),
    };
    let parent = if state.of == "b" { parent } else { rest[1].id };
    put(
        root,
        if state.packs { Pack } else { File },
        "1",
        &rest,
        whole,
    );
    if let Some((place, Damage::Directory)) = state.damaged {
        let mut path = packs::object_file(root, of.id);
        if place == FileInTrash {
            path.set_extension("trash");
        }
        std::fs::create_dir_all(path).unwrap();
    } else if let Some((place, damage)) = state.damaged {
        let mut object = of.clone();
        let len = object.bytes.len();
        let at = object
            .bytes
            .windows(32)
            .position(|w| w == parent.as_bytes())
            .unwrap();
        match damage {
            Damage::End => object.bytes[len - 1] ^= 1,
            Damage::Parent => object.bytes[at + 3] ^= 1,
            Damage::Magic => object.bytes[0] ^= 1,
            Damage::Cut | Damage::Empty | Damage::Directory => {}
        }
        put(root, place, "2", &[object], |mut bytes| {
            match damage {
                Damage::Cut => bytes.truncate(bytes.len() / 2),
                Damage::Empty => bytes.clear(),
                _ => {}
            }
            bytes
        });
    }
    if let Some(place) = state.intact {
        put(root, place, "3", &[of], whole);
    }
}

impl Case {
    fn log(&self, log: Vec<CommitInfo>) -> String {
        self.commits.names(log.into_iter().map(|info| info.id))
    }

    fn snapshot(&self, snapshot: &Snapshot) -> String {
        let history = snapshot
            .history()
            .into_iter()
            .map(|version| version.1.to_owned());
        format!(
            "{}: {}, {:?}",
            self.commits.names([snapshot.commit_id()]),
            history.collect::<Vec<_>>().join(""),
            snapshot.nodes()
        )
    }

    fn id(&self, name: &str) -> CommitId {
        self.commits.get(name).commit_id()
    }

    fn report(&self, report: VerifyReport) -> String {
        let mut text = format!("{} intact", report.intact);
        for (name, _) in report.damaged_refs {
            text += &format!(", damaged ref {name}");
        }
        let mut tell = |what: &str, ids: Vec<CommitId>| {
            if !ids.is_empty() {
                text += &format!(", {what} {}", self.commits.names(ids));
            }
        };
        tell("missing", report.missing);
        tell("damaged", report.damaged.into_iter().map(|d| d.0).collect());
        for (name, lost) in report.refs {
            tell(&format!("{name} lacks"), lost.into_iter().collect());
        }
        text
    }

    /// What is at `path` afterwards, as a reader finds it that knows nothing: which commits are stored, the
    /// refs, and what `verify` says.
    fn found(&self, path: &Path) -> String {
        let repo = Repository::open(path).unwrap();
        let named = self.commits.named.iter();
        let stored = named.filter(|(_, s)| repo.contains(s.commit_id()));
        let stored = stored.map(|named| named.0).collect::<String>();
        let refs = repo.refs().unwrap().into_iter();
        let refs = refs.map(|(name, id)| format!("{name}={}", self.commits.names([id])));
        let refs = refs.collect::<Vec<_>>().join(" ");
        format!(
            "{stored}; {refs}; {}",
            self.report(repo.verify(None).unwrap())
        )
    }

    fn server(&self) -> (RepositoryServer, RemoteRepository) {
        self.serve(ServerOptions::new())
    }

    fn serve(&self, options: ServerOptions) -> (RepositoryServer, RemoteRepository) {
        let handle = self.served.lock().unwrap().take();
        let handle = handle.unwrap_or_else(|| Repository::open(self.repo.path()).unwrap());
        let server = RepositoryServer::start_with(handle, "127.0.0.1:0", options).unwrap();
        let remote = RemoteRepository::new(&server.url()).unwrap();
        (server, remote)
    }

    fn empty(&self) -> Repository {
        Repository::init(self.dir.join("empty")).unwrap()
    }
}

type Out = Result<String, Error>;

struct Row {
    name: &'static str,
    run: fn(&Case) -> Out,
    /// What comes out if the parent of the tip is lost, and after an arrow what is there then.
    lost: &'static str,
}

/// What is there afterwards if a row does not say it.
const LOST: &str = "acg; main=c side=a; 2 intact, missing b, main lacks b";

/// The rows that put back an intact copy from the trash.
const MENDS: &[&str] = &[
    "repair",
    "repair, from nothing",
    "repair_from",
    "repair_with",
    "repair_from_with",
    "gc",
    "gc without a minimum age",
    "gc_with",
];

/// The rows that follow the link of a commit without reading all of it.
const READ_HEADERS: &[(&str, &str)] = &[
    ("b", "is_ancestor"),
    ("b", "push from it"),
    ("b", "push from it to who has the rest"),
    ("b", "fetch from a server of it"),
    ("b", "clone_to"),
    ("b", "clone_from, a server of it"),
    ("b", "clone_from_with_lock_timeout"),
    ("c", "is_ancestor"),
    ("c", "push from it"),
    ("c", "push from it to who has the rest"),
    ("c", "fetch from a server of it"),
    ("c", "clone_to"),
    ("c", "clone_from, a server of it"),
    ("c", "clone_from_with_lock_timeout"),
    ("c", "log_page, after"),
];

const fn row(name: &'static str, run: fn(&Case) -> Out, lost: &'static str) -> Row {
    Row { name, run, lost }
}

const ROWS: &[Row] = &[
    row(
        "init",
        |c| Repository::init(c.repo.path()).map(|_| "".into()),
        "",
    ),
    row(
        "open",
        |c| Repository::open(c.repo.path()).map(|_| "".into()),
        "",
    ),
    row(
        "contains",
        |c| {
            Ok(format!(
                "{:?}",
                ["a", "b", "c", "d"].map(|n| c.repo.contains(c.id(n)))
            ))
        },
        "[true, false, true, false]",
    ),
    row(
        "try_contains",
        |c| {
            let found = ["a", "b", "c", "d"].map(|n| c.repo.try_contains(c.id(n)).unwrap());
            Ok(format!("{found:?}"))
        },
        "[true, false, true, false]",
    ),
    row(
        "load",
        |c| c.repo.load(c.id("c")).map(|s| c.snapshot(&s)),
        "CommitNotFound(b)",
    ),
    row(
        "load, below it",
        |c| c.repo.load(c.id("a")).map(|s| c.snapshot(&s)),
        "a: a, []",
    ),
    row(
        "log",
        |c| c.repo.log(c.id("c")).map(|l| c.log(l)),
        "CommitNotFound(b)",
    ),
    row(
        "log_limited",
        |c| c.repo.log_limited(c.id("c"), 1).map(|l| c.log(l)),
        "c",
    ),
    row(
        "log_page",
        |c| c.repo.log_page(c.id("c"), 2, None).map(|l| c.log(l)),
        "CommitNotFound(b)",
    ),
    row(
        "log_page, after",
        |c| {
            c.repo
                .log_page(c.id("c"), 2, Some(c.id("c")))
                .map(|l| c.log(l))
        },
        "CommitNotFound(b)",
    ),
    row(
        "is_ancestor",
        |c| {
            c.repo
                .is_ancestor(c.id("a"), c.id("c"))
                .map(|is| is.to_string())
        },
        "CommitNotFound(b)",
    ),
    row(
        "is_ancestor, of itself",
        |c| {
            c.repo
                .is_ancestor(c.id("c"), c.id("c"))
                .map(|is| is.to_string())
        },
        "true",
    ),
    row(
        "is_ancestor, the other way",
        |c| {
            c.repo
                .is_ancestor(c.id("c"), c.id("a"))
                .map(|is| is.to_string())
        },
        "false",
    ),
    row(
        "forget",
        |c| {
            c.repo.store(c.commits.get("c"))?;
            c.repo.forget();
            c.repo.load(c.id("c")).map(|s| c.snapshot(&s))
        },
        "CommitNotFound(b)",
    ),
    row(
        "get_ref",
        |c| Ok(c.commits.names(c.repo.get_ref("main")?)),
        "c",
    ),
    row(
        "refs",
        |c| Ok(c.commits.names(c.repo.refs()?.into_iter().map(|r| r.1))),
        "ca",
    ),
    row(
        "checkout",
        |c| c.repo.checkout("main").map(|s| c.snapshot(&s)),
        "CommitNotFound(b)",
    ),
    row(
        "store, the tip",
        |c| c.repo.store(c.commits.get("c")).map(|_| "".into()),
        "",
    ),
    row(
        "store, what is below",
        |c| c.repo.store(c.commits.get("b")).map(|_| "".into()),
        " -> abcg; main=c side=a; 3 intact",
    ),
    row(
        "store, new commits",
        |c| c.repo.store(c.commits.get("e")).map(|_| "".into()),
        " -> acdeg; main=c side=a; 2 intact, missing b, main lacks b",
    ),
    row(
        "update_ref, to it",
        |c| {
            c.repo
                .update_ref("new", Some(c.id("c")), None)
                .map(|()| "".into())
        },
        " -> acg; main=c new=c side=a; 2 intact, missing b, main lacks b, new lacks b",
    ),
    row(
        "update_ref, to what is below",
        |c| {
            c.repo
                .update_ref("main", Some(c.id("b")), Some(c.id("c")))
                .map(|()| "".into())
        },
        "CommitNotFound(b)",
    ),
    row(
        "update_ref, away from it",
        |c| {
            c.repo
                .update_ref("main", Some(c.id("a")), Some(c.id("c")))
                .map(|()| "".into())
        },
        " -> acg; main=a side=a; 1 intact",
    ),
    row(
        "update_ref, no ref any more",
        |c| {
            c.repo
                .update_ref("main", None, Some(c.id("c")))
                .map(|()| "".into())
        },
        " -> acg; side=a; 1 intact",
    ),
    row(
        "publish",
        |c| {
            let base = Some(c.id("c"));
            c.repo
                .publish("main", c.commits.get("e"), base)
                .map(|s| c.snapshot(&s))
        },
        "e: abcde, [\"b\", \"c\", \"d\", \"e\"] -> acdeg; main=e side=a; 4 intact, missing b, main lacks b",
    ),
    row(
        "publish_with",
        |c| {
            let (new, base) = (c.commits.get("e"), Some(c.id("c")));
            c.repo
                .publish_with("main", new, base, Nodes::Implied)
                .map(|s| c.snapshot(&s))
        },
        "e: abcde, [\"b\", \"c\", \"d\", \"e\"] -> acdeg; main=e side=a; 4 intact, missing b, main lacks b",
    ),
    row(
        "publish_checked",
        |c| {
            let (new, base) = (c.commits.get("e"), Some(c.id("c")));
            let check = |_: &Snapshot| Ok::<_, Error>(());
            c.repo
                .publish_checked("main", new, base, Nodes::Explicit, check)
                .map(|s| c.snapshot(&s))
        },
        "e: abcde, [\"b\", \"c\", \"d\", \"e\"] -> acdeg; main=e side=a; 4 intact, missing b, main lacks b",
    ),
    row(
        "publish, beside it",
        |c| {
            c.repo
                .publish("side", c.commits.get("g"), Some(c.id("a")))
                .map(|s| c.snapshot(&s))
        },
        "g: ag, [\"g\"] -> acg; main=c side=g; 3 intact, missing b, main lacks b",
    ),
    row(
        "update",
        |c| {
            c.repo
                .update("main", |tip| {
                    Ok::<_, Error>(tip.unwrap().branch().commit("updated"))
                })
                .map(|s| c.snapshot(&s))
        },
        "CommitNotFound(b)",
    ),
    row(
        "compact_ref",
        |c| c.repo.compact_ref("main", 0).map(|s| c.snapshot(&s)),
        "CommitNotFound(b)",
    ),
    row(
        "push from it",
        |c| {
            let to = c.empty();
            let pushed = c.repo.push(&to, "main");
            pushed.map(|_| c.found(to.path()))
        },
        "CommitNotFound(b)",
    ),
    row(
        "push from it to who has the rest",
        |c| {
            c.other
                .update_ref("main", Some(c.id("a")), Some(c.id("e")))?;
            c.repo
                .push(&c.other, "main")
                .map(|_| c.found(c.other.path()))
        },
        "CommitNotFound(b)",
    ),
    row(
        "push to it",
        |c| c.other.push(&c.repo, "main").map(|_| "".into()),
        " -> acdeg; main=e side=a; 4 intact, missing b, main lacks b",
    ),
    row(
        "push to it, what it has",
        |c| c.other.push(&c.repo, "same").map(|_| "".into()),
        " -> acg; main=c same=c side=a; 2 intact, missing b, main lacks b, same lacks b",
    ),
    row(
        "push to a server of it",
        |c| {
            let (_server, remote) = c.server();
            c.other.push(&remote, "main").map(|_| "".into())
        },
        " -> acdeg; main=e side=a; 4 intact, missing b, main lacks b",
    ),
    row(
        "push to a server of it, what it has",
        |c| {
            let (_server, remote) = c.server();
            c.other.push(&remote, "same").map(|_| "".into())
        },
        " -> acg; main=c same=c side=a; 2 intact, missing b, main lacks b, same lacks b",
    ),
    row(
        "push to a server of it that checks",
        |c| {
            let check = |_: &Push<'_>| Ok(());
            let (_server, remote) = c.serve(ServerOptions::new().with_check(check));
            c.other.push(&remote, "main").map(|_| "".into())
        },
        "Io(HTTP 500: Io: the server has lost commit b) -> acdeg; main=c side=a; 2 intact, missing b, main lacks b",
    ),
    row(
        "fetch",
        |c| c.repo.fetch(&c.other, "main").map(|_| "".into()),
        " -> acdeg; main=c side=a; 2 intact, missing b, main lacks b",
    ),
    row(
        "fetch, what it has",
        |c| c.repo.fetch(&c.other, "same").map(|_| "".into()),
        "",
    ),
    row(
        "fetch from a server of it",
        |c| {
            let (to, (_server, remote)) = (c.empty(), c.server());
            to.fetch(&remote, "main").map(|_| c.found(to.path()))
        },
        "CommitNotFound(b)",
    ),
    row(
        "pull",
        |c| c.repo.pull(&c.other, "main").map(|_| "".into()),
        " -> acdeg; main=e side=a; 4 intact, missing b, main lacks b",
    ),
    row(
        "clone_to",
        |c| {
            c.repo
                .clone_to(c.dir.join("clone"))
                .map(|to| c.found(to.path()))
        },
        "CommitNotFound(b)",
    ),
    row(
        "clone_from, a server of it",
        |c| {
            let (_server, remote) = c.server();
            Repository::clone_from(&remote, c.dir.join("clone")).map(|to| c.found(to.path()))
        },
        "CommitNotFound(b)",
    ),
    row(
        "clone_from, onto it",
        |c| Repository::clone_from(&c.other, c.repo.path()).map(|_| "".into()),
        " -> acdeg; main=e same=c side=a; 4 intact, missing b, main lacks b, same lacks b",
    ),
    row(
        "clone_from_with_lock_timeout",
        |c| {
            let to = c.dir.join("clone");
            Repository::clone_from_with_lock_timeout(&c.repo, to, Some(LIMIT))
                .map(|to| c.found(to.path()))
        },
        "CommitNotFound(b)",
    ),
    row(
        "copy_refs_from",
        |c| c.repo.copy_refs_from(&c.other).map(|()| "".into()),
        " -> acdeg; main=e same=c side=a; 4 intact, missing b, main lacks b, same lacks b",
    ),
    row(
        "verify",
        |c| c.repo.verify(None).map(|r| c.report(r)),
        "2 intact, missing b, main lacks b",
    ),
    row(
        "verify, of one",
        |c| c.repo.verify(Some(c.id("c"))).map(|r| c.report(r)),
        "1 intact, missing b, main lacks b",
    ),
    row(
        "verify_with",
        |c| {
            let mut steps = 0;
            let report = c.repo.verify_with(None, |_| {
                steps += 1;
                Ok::<_, Error>(())
            });
            report.map(|r| format!("{}, told: {}", c.report(r), steps > 0))
        },
        "2 intact, missing b, main lacks b, told: true",
    ),
    row(
        "verify_all",
        |c| c.repo.verify_all().map(|r| c.report(r)),
        "3 intact, missing b, main lacks b",
    ),
    row(
        "verify_all_with",
        |c| {
            let mut told = 0;
            let report = c.repo.verify_all_with(|_| {
                told += 1;
                Ok::<_, Error>(())
            });
            report.map(|r| format!("{}, told: {}", c.report(r), told > 0))
        },
        "3 intact, missing b, main lacks b, told: true",
    ),
    row(
        "repair",
        |c| {
            let report = c.repo.repair(&c.other)?;
            Ok(c.report(report.left))
        },
        "3 intact -> abcg; main=c side=a; 3 intact",
    ),
    row(
        "repair, from nothing",
        |c| {
            let report = c.repo.repair(&c.empty())?;
            Ok(c.report(report.left))
        },
        "2 intact, missing b, main lacks b",
    ),
    row(
        "repair_from",
        |c| {
            let report = c.repo.repair_from(c.commits.get("c"))?;
            Ok(c.report(report.left))
        },
        "3 intact -> abcg; main=c side=a; 3 intact",
    ),
    row(
        "repair_with",
        |c| {
            let mut told = 0;
            let report = c.repo.repair_with(&c.other, |_| {
                told += 1;
                Ok::<_, Error>(())
            })?;
            Ok(format!("{}, told: {}", c.report(report.left), told > 0))
        },
        "3 intact, told: true -> abcg; main=c side=a; 3 intact",
    ),
    row(
        "repair_from_with",
        |c| {
            let mut told = 0;
            let report = c.repo.repair_from_with(c.commits.get("c"), |_| {
                told += 1;
                Ok::<_, Error>(())
            })?;
            Ok(format!("{}, told: {}", c.report(report.left), told > 0))
        },
        "3 intact, told: true -> abcg; main=c side=a; 3 intact",
    ),
    row(
        "gc",
        |c| {
            let report = c.repo.gc(&GcOptions::new())?;
            let removed = c.commits.names(report.removed);
            Ok(format!(
                "{} reachable, {} recent, {removed} removed",
                report.reachable, report.recent
            ))
        },
        "CommitNotFound(b)",
    ),
    row(
        "gc, a dry run",
        |c| {
            let report = c.repo.gc(&GcOptions::new().with_dry_run(true))?;
            let removed = c.commits.names(report.removed);
            Ok(format!(
                "{} reachable, {} recent, {removed} removed",
                report.reachable, report.recent
            ))
        },
        "CommitNotFound(b)",
    ),
    row(
        "gc without a minimum age",
        |c| {
            let report = c.repo.gc(&GcOptions::new().with_min_age(Duration::ZERO))?;
            let removed = c.commits.names(report.removed);
            Ok(format!(
                "{} reachable, {} recent, {removed} removed",
                report.reachable, report.recent
            ))
        },
        "CommitNotFound(b)",
    ),
    row(
        "gc_with",
        |c| {
            let report = c.repo.gc_with(&GcOptions::new(), |_| Ok::<_, Error>(()))?;
            let removed = c.commits.names(report.removed);
            Ok(format!(
                "{} reachable, {} recent, {removed} removed",
                report.reachable, report.recent
            ))
        },
        "CommitNotFound(b)",
    ),
    row(
        "pack",
        |c| c.repo.pack(&PackOptions::new()).map(|_| "".into()),
        "",
    ),
    row(
        "pack_with",
        |c| {
            let done = c
                .repo
                .pack_with(&PackOptions::new(), |_| Ok::<_, Error>(()));
            done.map(|_| "".into())
        },
        "",
    ),
];

/// What a call returned, and what is there afterwards.
#[derive(Clone, Debug, PartialEq)]
struct Outcome {
    result: String,
    after: String,
}

/// Two handles of the repository at `root`, which `state` describes.
fn handles(state: &State, root: &Path, a: CommitId) -> [Repository; 2] {
    let hidden = root.with_extension("hidden");
    let later = ["2", "3"].map(|name| format!("{name:0>32}.pack"));
    let later = later.map(|name| (root.join("packs").join(&name), hidden.join(name)));
    if state.open {
        std::fs::create_dir(&hidden).unwrap();
        for (path, hidden) in later.iter().filter(|(path, _)| path.exists()) {
            std::fs::rename(path, hidden).unwrap();
        }
    }
    let handles = [(); 2].map(|()| Repository::open(root).unwrap());
    if state.open {
        assert!(handles.iter().all(|repo| repo.contains(a)));
        for (path, hidden) in later.iter().filter(|(_, hidden)| hidden.exists()) {
            std::fs::rename(hidden, path).unwrap();
        }
    }
    handles
}

/// Runs every row on a repository like the one of `state`.
fn outcomes(state: &State, dir: &Path) -> Vec<Outcome> {
    let (send, receive) = mpsc::channel();
    let (of, at) = (state.clone(), dir.to_owned());
    let thread = std::thread::spawn(move || {
        let mut commits = Commits::new();
        let (hole, other) = (at.join("hole"), at.join("other"));
        make(&commits, &of, &hole);
        let intact = Repository::init(&other).unwrap();
        intact.publish("main", commits.get("e"), None).unwrap();
        intact.publish("same", commits.get("c"), None).unwrap();
        for (i, row) in ROWS.iter().enumerate() {
            let dir = at.join(i.to_string());
            copy_directory(&hole, &dir.join("repo"));
            copy_directory(&other, &dir.join("other"));
            let a = commits.get("a").commit_id();
            let [repo, served] = handles(&of, &dir.join("repo"), a);
            let case = Case {
                commits,
                repo,
                served: Mutex::new(Some(served)),
                other: Repository::open(dir.join("other")).unwrap(),
                dir: dir.clone(),
            };
            let result = match (row.run)(&case) {
                Ok(result) => result,
                Err(Error::CommitNotFound(id)) => {
                    let id = case.commits.name(&id);
                    let id = if id.len() == 1 { &id } else { "?" };
                    format!("CommitNotFound({id})")
                }
                Err(Error::InvalidFormat(_)) => "InvalidFormat".into(),
                Err(Error::Io { message, .. }) => {
                    let message = case.commits.name(&message);
                    format!("Io({})", message.split(',').next().unwrap())
                }
                Err(e) => case.commits.name(&format!("{e:?}")),
            };
            let refs = std::fs::read_dir(case.repo.path().join("refs")).unwrap();
            let mut refs = refs.map(|file| file.unwrap().path());
            let locked = refs.find(|path| path.extension().is_some_and(|end| end == "lock"));
            assert_eq!(locked, None, "{of:?}, {}", row.name);
            let after = case.found(case.repo.path());
            if send.send(Outcome { result, after }).is_err() {
                return;
            }
            commits = case.commits;
            std::fs::remove_dir_all(dir).unwrap();
        }
    });
    let mut found = Vec::new();
    for row in ROWS {
        match receive.recv_timeout(LIMIT) {
            Ok(outcome) => found.push(outcome),
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("{state:?}, {}: does not end", row.name),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    thread.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    found
}

/// [`outcomes`] of each of `states`.
fn all_outcomes(states: Vec<State>) -> Vec<(State, Vec<Outcome>)> {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    let name = format!("chronograph-holes-{}-{call}", std::process::id());
    let root = std::env::temp_dir().join(name);
    let next = Arc::new(AtomicUsize::new(0));
    let states = Arc::new(states);
    let work = || {
        let (root, next, states) = (root.clone(), next.clone(), states.clone());
        std::thread::spawn(move || {
            let mut done = Vec::new();
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(state) = states.get(i) else {
                    return done;
                };
                let found = outcomes(state, &root.join(i.to_string()));
                done.push((i, (state.clone(), found)));
            }
        })
    };
    // (Not scoped threads: they would wait for a call that does not end.)
    let threads: Vec<_> = (0..4).map(|_| work()).collect();
    let done = threads
        .into_iter()
        .flat_map(|thread| thread.join().unwrap());
    let mut done: Vec<_> = done.collect();
    done.sort_by_key(|found| found.0);
    std::fs::remove_dir_all(&root).unwrap();
    done.into_iter().map(|found| found.1).collect()
}

const DAMAGES: [Damage; 5] = [
    Damage::End,
    Damage::Parent,
    Damage::Magic,
    Damage::Cut,
    Damage::Empty,
];

fn state(
    packs: bool,
    of: &'static str,
    damaged: Option<(Place, Damage)>,
    intact: Option<Place>,
) -> State {
    State {
        packs,
        of,
        damaged,
        intact,
        open: false,
    }
}

/// Files take about ten times as long on Windows, so only one in four of the `states` there, in groups of `n`.
fn some(states: Vec<State>, n: usize) -> Vec<State> {
    let step = if cfg!(windows) { 4 } else { 1 };
    let groups = states.chunks(n).step_by(step);
    groups.flatten().cloned().collect()
}

#[test]
fn a_lost_parent_is_the_same_with_packs_and_without() {
    let mut states = vec![state(false, "b", None, None), state(true, "b", None, None)];
    // Nothing says what was in a pack of which nothing is left.
    for damage in [Damage::Cut, Damage::Empty] {
        for place in [Pack, PackInTrash] {
            states.push(state(true, "b", Some((place, damage)), None));
        }
    }
    for (state, found) in all_outcomes(states) {
        for (row, found) in ROWS.iter().zip(found) {
            let (result, after) = row.lost.split_once(" -> ").unwrap_or((row.lost, LOST));
            let expected = Outcome {
                result: result.into(),
                after: after.into(),
            };
            assert_eq!(found, expected, "{state:?}, {}", row.name);
        }
    }
}

#[test]
fn a_damaged_commit_is_the_same_in_a_pack_and_in_a_file() {
    let mut states = Vec::new();
    for of in ["b", "c"] {
        for damage in [Damage::End, Damage::Parent, Damage::Magic] {
            for (file, pack) in [(File, Pack), (FileInTrash, PackInTrash)] {
                states.push(state(false, of, Some((file, damage)), None));
                states.push(state(true, of, Some((file, damage)), None));
                states.push(state(true, of, Some((pack, damage)), None));
            }
        }
    }
    for of_a_kind in all_outcomes(some(states, 3)).chunks(3) {
        let (_, file) = &of_a_kind[0];
        for (state, found) in &of_a_kind[1..] {
            for ((row, found), file) in ROWS.iter().zip(found).zip(file) {
                assert_eq!(found, file, "{state:?}, {}", row.name);
            }
        }
    }
}

#[test]
fn one_intact_copy_is_as_good_as_no_damage() {
    let is_pack = |place| matches!(place, Pack | PackInTrash);
    let mut states = vec![
        state(false, "b", None, Some(File)),
        state(true, "b", None, Some(Pack)),
        state(true, "c", None, Some(Pack)),
    ];
    for of in ["b", "c"] {
        for damage in DAMAGES {
            for damaged in [File, Pack, FileInTrash, PackInTrash] {
                for intact in [File, Pack, FileInTrash, PackInTrash] {
                    if damaged == intact && !is_pack(intact) {
                        continue;
                    }
                    states.push(state(true, of, Some((damaged, damage)), Some(intact)));
                    if !is_pack(damaged) && !is_pack(intact) {
                        states.push(state(false, of, Some((damaged, damage)), Some(intact)));
                    }
                }
            }
        }
        for damaged in [File, FileInTrash] {
            let directory = Some((damaged, Damage::Directory));
            states.push(state(true, of, directory, Some(Pack)));
        }
        let directory = Some((FileInTrash, Damage::Directory));
        states.push(state(false, of, directory, Some(File)));
    }
    // The same on handles that were open before.
    let new = |state: &&State| state.packs && matches!(state.intact, Some(File | Pack));
    let open = states.iter().filter(new).cloned();
    let open: Vec<_> = open
        .map(|state| State {
            open: true,
            ..state
        })
        .collect();
    states.extend(open);
    let mut all = all_outcomes(some(states, 1)).into_iter();
    let (_, undamaged) = all.next().unwrap();
    for (state, found) in all {
        let in_trash = matches!(state.intact, Some(FileInTrash | PackInTrash));
        for ((row, found), undamaged) in ROWS.iter().zip(found).zip(&undamaged) {
            let about = format!("{state:?}, {}: {found:?}", row.name);
            let mut expected = undamaged.clone();
            if in_trash {
                expect_from_trash(&state, row, &found, &mut expected);
            }
            assert_eq!(found, expected, "{about}");
        }
    }
}

/// Changes `expected` where it matters that the only intact copy is in the trash.
fn expect_from_trash(state: &State, row: &Row, found: &Outcome, expected: &mut Outcome) {
    let lacks = format!("damaged {}", state.of);
    let (damaged, damage) = state.damaged.unwrap();
    // Nothing says what was in a pack of which nothing is left.
    let is_nothing = damaged == Pack && matches!(damage, Damage::Cut | Damage::Empty);
    if is_nothing || !matches!(damaged, File | Pack) {
        return; // Then all copies are in the trash, and the intact one is found there.
    }
    // `verify` looks into the trash only if there is no copy outside of it: the next collection deletes what
    // is there. So the commit counts as damaged until something puts the intact copy back. Every collection
    // and repair does.
    if row.name.starts_with("verify") {
        assert!(
            found.result.contains(&lacks),
            "{state:?}, {}: {found:?}",
            row.name
        );
        expected.result.clone_from(&found.result);
    }
    // The state afterwards is what `verify` says then, so the same. It is without damage if no ref leads to the
    // commit any more, or if the call has used a commit in a damaged pack: that gives it a new file.
    let (stored, _) = expected.after.rsplit_once(';').unwrap();
    if !MENDS.contains(&row.name) && found.after != expected.after {
        let same = found.after.starts_with(stored) && found.after.contains(&lacks);
        assert!(same, "{state:?}, {}: {found:?}", row.name);
        expected.after.clone_from(&found.after);
    }
    // The header of a commit is compared with those in the packs that the handle has listed, but not with a
    // file in the trash: that would be one more look at the disk for every commit of every history. So a
    // wrong parent is followed until the next collection or repair, with packs and without them.
    if damage == Damage::Parent
        && state.intact == Some(FileInTrash)
        && READ_HEADERS.contains(&(state.of, row.name))
    {
        expected.result = "CommitNotFound(?)".into();
    }
}
