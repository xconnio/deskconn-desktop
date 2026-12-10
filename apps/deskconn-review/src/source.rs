//! A repository's uncommitted changes, as against its last commit, or a commit's, as against the
//! one before it, through the daemon's git and file procedures: on this machine as on the others.
//!
//! Only what's changed is listed at first, with a new folder as one entry, as `git status` lists
//! it: a new folder's files are listed when it's opened, a level at a time, and a file's changes
//! are read when they're to be shown. A large repository, or a large new folder, such as a
//! build's output, is then no slower to open than a small one.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use deskconn_daemon::{Daemon, Machine};
use futures::{StreamExt, future, stream};
use serde::{Deserialize, Deserializer};

use crate::diff;
use crate::noise::{self, Noise};

/// The largest file whose changes are shown, on either side: the most the daemon shows of a
/// commit's.
const MAX_FILE: usize = 2 * 1024 * 1024;
/// How many folders are listed from a machine at once.
const LISTS_AT_ONCE: usize = 8;
/// How many commits are listed at a time: the latest, and then more as they're asked for.
pub const COMMITS: usize = 50;

const GIT_STATUS: &str = "com.deskconn.git.status";
const GIT_LOG: &str = "com.deskconn.git.log";
const GIT_BRANCH: &str = "com.deskconn.git.branch";
const GIT_COMMIT_FILES: &str = "com.deskconn.git.commit_files";
const GIT_SHOW: &str = "com.deskconn.git.show";
const FILE_BROWSE: &str = "com.deskconn.file.browse";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Added,
    Modified,
    Deleted,
    /// Moved, from the entry's old path.
    Renamed,
    /// New, and not yet added to git.
    Untracked,
}

impl Status {
    /// The letter git's short status shows it by.
    pub fn letter(self) -> &'static str {
        match self {
            Status::Added => "A",
            Status::Modified => "M",
            Status::Deleted => "D",
            Status::Renamed => "R",
            Status::Untracked => "U",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::Added => "Added",
            Status::Modified => "Modified",
            Status::Deleted => "Deleted",
            Status::Renamed => "Renamed",
            Status::Untracked => "Untracked",
        }
    }
}

/// A file or a new folder that's changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Its path in the repository, with `/` between its parts.
    pub path: String,
    pub status: Status,
    /// Where it was, if it was renamed.
    pub old_path: Option<String>,
    /// Whether it's a new folder, whose files are listed when it's opened.
    pub folder: bool,
    pub noise: Option<Noise>,
}

impl Entry {
    fn new(path: String, status: Status, folder: bool) -> Self {
        Self {
            noise: noise::noise(&path),
            path,
            status,
            old_path: None,
            folder,
        }
    }

    fn renamed(path: String, old_path: String) -> Self {
        Self {
            old_path: Some(old_path),
            ..Self::new(path, Status::Renamed, false)
        }
    }

    /// Its name, after the folders it's in.
    pub fn name(&self) -> &str {
        self.path.rsplit_once('/').map_or(&self.path, |(_, name)| name)
    }

    /// The folders it's in, if any.
    pub fn parent(&self) -> Option<&str> {
        self.path.rsplit_once('/').map(|(parent, _)| parent)
    }
}

/// What can be shown of a file's changes.
#[derive(Clone, Debug)]
pub enum Content {
    Text(diff::Diff),
    Binary,
    TooLarge,
    /// Why it couldn't be read.
    Unreadable(String),
}

impl Content {
    /// How many lines it adds and removes, if it's text.
    pub fn counts(&self) -> Option<(usize, usize)> {
        match self {
            Content::Text(diff) => Some((diff.added, diff.removed)),
            _ => None,
        }
    }
}

/// A commit, as the list of them shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub sha: String,
    /// The commit it follows, its first parent: none for the first.
    pub parent: Option<String>,
    pub subject: String,
    /// What its message says after the subject, if anything.
    pub body: String,
    pub author: String,
    /// When it was made, in seconds since 1970.
    pub time: i64,
    /// Whether it's on the branch checked out but not on the one it's to go into, as a branch's
    /// own commits are.
    pub on_branch: bool,
}

impl Commit {
    pub fn short(&self) -> &str {
        &self.sha[..self.sha.len().min(7)]
    }
}

/// The latest commits, and the branch the checked-out one is to go into, if it's another.
#[derive(Clone, Debug, Default)]
pub struct Commits {
    pub list: Vec<Commit>,
    pub base: Option<String>,
    /// Whether there are more, older ones, to be listed.
    pub more: bool,
}

/// A repository opened on its machine: where it is, and the connection to read it through.
pub struct Repository {
    machine: Machine,
    /// The repository's top folder on its machine.
    pub root: String,
    daemon: Daemon,
    /// What git ignores in it, by path in the repository, as the daemon lists it: a folder's
    /// files are left out with it.
    ignored: HashSet<String>,
}

impl Repository {
    /// The machine the repository is on.
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    /// Opens the repository that path is in, on machine, for its changes, by path. A relative
    /// path is from the home folder, as `~/` is.
    pub async fn open(dir: &Path, machine: &Machine, path: &str) -> Result<(Self, Vec<Entry>)> {
        let path = path.trim();
        if path.is_empty() {
            bail!("Type the path of a git repository");
        }
        let daemon = Daemon::connect(dir).await?;
        let (root, ignored, mut entries) = open_repository(&daemon, machine, &remote_path(path))
            .await
            .map_err(|err| tidy(err, path))?;
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let repository = Self {
            machine: machine.clone(),
            root,
            daemon,
            ignored,
        };
        Ok((repository, entries))
    }

    /// What's in a new folder, a level down: the files and the folders in it, but for what git
    /// ignores.
    pub async fn folder(&self, folder: &str) -> Result<Vec<Entry>> {
        let browse: Browse = self
            .call(
                FILE_BROWSE,
                serde_json::json!({ "path": self.absolute(folder), "limit": 0 }),
            )
            .await?;
        let mut entries: Vec<Entry> = browse
            .entries
            .into_iter()
            .filter_map(|entry| {
                let path = self.relative(&entry.path);
                let ignored =
                    self.ignored.contains(&path) || self.ignored.iter().any(|dir| path.starts_with(&format!("{dir}/")));
                // A repository of its own, inside, isn't this one's.
                let ignored = ignored || path.ends_with("/.git");
                let folder = entry.is_dir && !entry.is_symlink;
                (!ignored).then(|| Entry::new(path, Status::Untracked, folder))
            })
            .collect();
        // Folders first, as a file manager lists them.
        entries.sort_by(|a, b| b.folder.cmp(&a.folder).then_with(|| a.path.cmp(&b.path)));
        Ok(entries)
    }

    /// The latest commits, the last first, but for the first skip of them.
    pub async fn commits(&self, skip: usize) -> Result<Commits> {
        let (log, branch) = future::join(
            self.call::<GitLog>(
                GIT_LOG,
                serde_json::json!({ "path": self.root, "skip": skip, "limit": COMMITS }),
            ),
            self.call::<GitBranch>(GIT_BRANCH, serde_json::json!({ "path": self.root })),
        )
        .await;
        // Without the branch they're to go into, they're listed all the same, none marked.
        Ok(commits(log?, branch.unwrap_or_default()))
    }

    /// The files a commit changed.
    pub async fn commit_files(&self, commit: &Commit) -> Result<Vec<Entry>> {
        let changed: GitCommitFiles = self
            .call(
                GIT_COMMIT_FILES,
                serde_json::json!({ "path": self.root, "sha": commit.sha }),
            )
            .await?;
        let mut entries: Vec<Entry> = changed
            .files
            .into_iter()
            .map(|file| changed_entry(&self.root, &file))
            .collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }

    /// A file's changes: uncommitted, or a commit's when there's one.
    pub async fn read(&self, entry: &Entry, commit: Option<&Commit>) -> Content {
        let read = match commit {
            Some(commit) => self.read_commit(entry, commit).await,
            None => self.read_uncommitted(entry).await,
        };
        match read {
            Ok((old, new)) => compare(old, new),
            Err(err) => Content::Unreadable(format!("{err:#}")),
        }
    }

    /// A file as it was last committed and as it is.
    async fn read_uncommitted(&self, entry: &Entry) -> Result<(Side, Side)> {
        let old = async {
            match entry.status {
                Status::Added | Status::Untracked => Ok(Side::Absent),
                // Absent for a repository without commits yet, as the daemon tells.
                _ => {
                    self.show("HEAD", entry.old_path.as_deref().unwrap_or(&entry.path))
                        .await
                }
            }
        };
        let new = async {
            if entry.status == Status::Deleted {
                return Ok(Side::Absent);
            }
            let file = self.absolute(&entry.path);
            // Too large to show is too large to fetch: asked first, rather than found out after.
            let stat: Stat = self
                .call(FILE_BROWSE, serde_json::json!({ "path": file, "limit": 0 }))
                .await?;
            if stat.size > MAX_FILE as i64 {
                return Ok(Side::TooLarge);
            }
            Ok(Side::Data(self.daemon.read_file(&self.machine.realm, &file).await?))
        };
        future::try_join(old, new).await
    }

    /// A file as it was before a commit and as the commit left it.
    async fn read_commit(&self, entry: &Entry, commit: &Commit) -> Result<(Side, Side)> {
        let old = async {
            match (&commit.parent, entry.status) {
                (Some(parent), Status::Modified | Status::Deleted | Status::Renamed) => {
                    self.show(parent, entry.old_path.as_deref().unwrap_or(&entry.path))
                        .await
                }
                _ => Ok(Side::Absent),
            }
        };
        let new = async {
            match entry.status {
                Status::Deleted => Ok(Side::Absent),
                _ => self.show(&commit.sha, &entry.path).await,
            }
        };
        future::try_join(old, new).await
    }

    /// A file, by its path in the repository, as it is in a commit.
    async fn show(&self, rev: &str, file: &str) -> Result<Side> {
        let shown: GitShow = self
            .call(
                GIT_SHOW,
                serde_json::json!({ "path": self.root, "rev": rev, "file": file }),
            )
            .await?;
        Ok(if !shown.exists {
            Side::Absent
        } else if shown.too_large {
            Side::TooLarge
        } else if shown.binary {
            Side::Binary
        } else {
            Side::Data(shown.content.into_bytes())
        })
    }

    async fn call<T: for<'de> Deserialize<'de>>(&self, procedure: &str, request: serde_json::Value) -> Result<T> {
        call(&self.daemon, &self.machine, procedure, request).await
    }

    /// A path on the machine, from one in the repository.
    fn absolute(&self, path: &str) -> String {
        format!("{}/{path}", self.root)
    }

    /// A path in the repository, from one on the machine.
    fn relative(&self, path: &str) -> String {
        relative(&self.root, path)
    }
}

/// A path in the repository at root, from one on the machine.
fn relative(root: &str, path: &str) -> String {
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
        .to_owned()
}

/// A path as the daemon takes it: rooted, or from the home folder.
fn remote_path(path: &str) -> String {
    match path.strip_prefix('~') {
        Some(rest) => rest.trim_start_matches('/').to_owned(),
        None => path.to_owned(),
    }
}

/// A side of a file's changes: as it was, or as it is.
enum Side {
    /// It isn't there, on that side.
    Absent,
    Data(Vec<u8>),
    Binary,
    TooLarge,
}

fn compare(old: Side, new: Side) -> Content {
    let too_large = |side: &Side| match side {
        Side::TooLarge => true,
        Side::Data(data) => data.len() > MAX_FILE,
        _ => false,
    };
    let binary = |side: &Side| match side {
        Side::Binary => true,
        Side::Data(data) => is_binary(data),
        _ => false,
    };
    if too_large(&old) || too_large(&new) {
        return Content::TooLarge;
    }
    if binary(&old) || binary(&new) {
        return Content::Binary;
    }
    let text = |side: Side| match side {
        Side::Data(data) => String::from_utf8_lossy(&data).into_owned(),
        _ => String::new(),
    };
    Content::Text(diff::diff(&text(old), &text(new)))
}

/// Whether data is binary rather than text, as git tells: a zero byte near its start.
fn is_binary(data: &[u8]) -> bool {
    data[..data.len().min(8000)].contains(&0)
}

/// The commits listed, each marked as the branch's own or not, and the branch they're to go
/// into: only a branch of its own has one, checked out on it the branch is the base.
fn commits(log: GitLog, branch: GitBranch) -> Commits {
    let own: HashSet<&str> = branch.commits.iter().map(String::as_str).collect();
    let list: Vec<Commit> = log
        .commits
        .into_iter()
        .map(|commit| Commit {
            on_branch: own.contains(commit.sha.as_str()),
            parent: commit.parents.into_iter().next(),
            sha: commit.sha,
            subject: commit.subject,
            body: commit.body.trim().to_owned(),
            author: commit.author.name,
            time: commit.time,
        })
        .collect();
    let base = Some(branch.base).filter(|base| !base.is_empty() && list.iter().any(|commit| commit.on_branch));
    Commits {
        list,
        base,
        more: log.more,
    }
}

/// A list from the daemon, which sends an empty one as null, as Go does.
fn null_as_empty<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct GitStatus {
    is_repo: bool,
    #[serde(default)]
    repo_root: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    entries: Vec<GitStatusEntry>,
}

#[derive(Deserialize)]
struct GitStatusEntry {
    path: String,
    status: String,
    #[serde(default)]
    old_path: String,
}

#[derive(Deserialize)]
struct GitLog {
    #[serde(default, deserialize_with = "null_as_empty")]
    commits: Vec<GitCommit>,
    #[serde(default)]
    more: bool,
}

#[derive(Deserialize)]
struct GitCommit {
    sha: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    parents: Vec<String>,
    author: GitPerson,
    #[serde(default)]
    time: i64,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    body: String,
}

#[derive(Deserialize)]
struct GitPerson {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize, Default)]
struct GitBranch {
    /// The branch it's to go into, by its short name.
    #[serde(default)]
    base: String,
    /// The commits on the branch checked out but not on the base.
    #[serde(default, deserialize_with = "null_as_empty")]
    commits: Vec<String>,
}

#[derive(Deserialize)]
struct GitCommitFiles {
    #[serde(default, deserialize_with = "null_as_empty")]
    files: Vec<GitStatusEntry>,
}

#[derive(Deserialize)]
struct GitShow {
    #[serde(default)]
    exists: bool,
    #[serde(default)]
    binary: bool,
    #[serde(default)]
    too_large: bool,
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct Browse {
    #[serde(default, deserialize_with = "null_as_empty")]
    entries: Vec<BrowseEntry>,
}

/// A file, as browsing it says: its size.
#[derive(Deserialize)]
struct Stat {
    #[serde(default)]
    size: i64,
}

#[derive(Deserialize)]
struct BrowseEntry {
    path: String,
    #[serde(default)]
    is_dir: bool,
    #[serde(default)]
    is_symlink: bool,
}

/// Calls a procedure of the machine, with its JSON request and result.
async fn call<T: for<'de> Deserialize<'de>>(
    daemon: &Daemon,
    machine: &Machine,
    procedure: &str,
    request: serde_json::Value,
) -> Result<T> {
    let result = daemon
        .call(&machine.realm, procedure, &serde_json::to_vec(&request)?)
        .await
        .map_err(|err| explain(procedure, machine, err))?;
    serde_json::from_slice(&result).with_context(|| format!("read the result of {procedure}"))
}

/// Says what's to be done about an error, where it's known.
fn explain(procedure: &str, machine: &Machine, err: anyhow::Error) -> anyhow::Error {
    let message = err.to_string();
    if message.contains("no_such_procedure") && procedure.starts_with("com.deskconn.git.") {
        anyhow!(
            "The machine's Code Review app, which Review reads git through, is turned off. \
             Turn it on with `desk app enable {} code-review`.",
            machine.name
        )
    } else if message.contains("no_such_procedure") {
        anyhow!("The machine's Files app, which Review reads files through, is turned off.")
    } else {
        err
    }
}

/// An error from the daemon, in plain words: without its URI, and saying which path is missing
/// as it was typed.
fn tidy(err: anyhow::Error, typed: &str) -> anyhow::Error {
    let message = err.to_string();
    let message = match message.strip_prefix("wamp.error.") {
        Some(rest) => rest.split_once(": ").map_or(rest, |(_, rest)| rest).to_owned(),
        None => message,
    };
    if message.starts_with("stat ") && message.ends_with("no such file or directory") {
        anyhow!("{typed} doesn't exist")
    } else {
        anyhow!(message)
    }
}

/// A file the daemon lists as changed, in the repository at root: as modified, whatever else
/// it may say, but for what's known.
fn changed_entry(root: &str, file: &GitStatusEntry) -> Entry {
    let path = relative(root, &file.path);
    match file.status.as_str() {
        "added" => Entry::new(path, Status::Added, false),
        "deleted" => Entry::new(path, Status::Deleted, false),
        "renamed" if !file.old_path.is_empty() => Entry::renamed(path, relative(root, &file.old_path)),
        _ => Entry::new(path, Status::Modified, false),
    }
}

/// What `git.status` lists: the changes, but for new files and folders, which are by the folder
/// they're in, and what git ignores.
struct Sorted {
    entries: Vec<Entry>,
    /// New files and folders, rooted, by the folder they're in, rooted.
    untracked: BTreeMap<String, Vec<String>>,
    ignored: HashSet<String>,
}

fn sort_status(root: &str, status: Vec<GitStatusEntry>) -> Sorted {
    let mut sorted = Sorted {
        entries: Vec::new(),
        untracked: BTreeMap::new(),
        ignored: HashSet::new(),
    };
    for entry in status {
        match entry.status.as_str() {
            "untracked" => {
                let parent = entry.path.rsplit_once('/').map_or("", |(parent, _)| parent).to_owned();
                sorted
                    .untracked
                    .entry(parent)
                    .or_default()
                    .push(relative(root, &entry.path));
            }
            "ignored" => {
                sorted.ignored.insert(relative(root, &entry.path));
            }
            _ => sorted.entries.push(changed_entry(root, &entry)),
        }
    }
    sorted
}

/// The repository's top folder, what git ignores in it, and its changes.
async fn open_repository(
    daemon: &Daemon,
    machine: &Machine,
    path: &str,
) -> Result<(String, HashSet<String>, Vec<Entry>)> {
    let status: GitStatus = call(daemon, machine, GIT_STATUS, serde_json::json!({ "path": path })).await?;
    if !status.is_repo {
        bail!("{} isn't in a git repository", if path.is_empty() { "~" } else { path });
    }
    let root = status.repo_root.trim_end_matches('/').to_owned();
    let Sorted {
        mut entries,
        untracked,
        ignored,
    } = sort_status(&root, status.entries);
    // The daemon lists a new folder as one entry, without saying it's a folder: each folder's
    // listing tells which of them are.
    let listed: Vec<Result<(Vec<String>, HashSet<String>)>> = stream::iter(untracked)
        .map(|(parent, paths)| async move {
            let browse: Browse = call(
                daemon,
                machine,
                FILE_BROWSE,
                serde_json::json!({ "path": parent, "limit": 0 }),
            )
            .await?;
            let folders = browse
                .entries
                .into_iter()
                .filter(|entry| entry.is_dir && !entry.is_symlink)
                .map(|entry| entry.path)
                .collect();
            Ok((paths, folders))
        })
        .buffer_unordered(LISTS_AT_ONCE)
        .collect()
        .await;
    for listed in listed {
        let (paths, folders) = listed?;
        for path in paths {
            let folder = folders.contains(&format!("{root}/{path}"));
            entries.push(Entry::new(path, Status::Untracked, folder));
        }
    }
    Ok((root, ignored, entries))
}

/// A folder, as a picker shows it: where it is, the folders in it, and whether it's a git
/// repository's top folder.
pub struct Folder {
    /// Its path: rooted, or `~` for the home folder where the machine doesn't say where that is.
    pub path: String,
    pub folders: Vec<Subfolder>,
    pub is_repo: bool,
}

pub struct Subfolder {
    pub name: String,
    pub path: String,
    /// Whether it's a git repository's top folder, where that's known without asking further.
    pub is_repo: Option<bool>,
}

/// The folders in the folder at path on machine, but for hidden ones, by name. A relative path is
/// from the home folder, as `~/` is.
pub async fn browse(dir: &Path, machine: &Machine, path: &str) -> Result<Folder> {
    let path = path.trim();
    let path = if path.is_empty() { "~" } else { path };
    let daemon = Daemon::connect(dir).await?;
    let listed: Browse = call(
        &daemon,
        machine,
        FILE_BROWSE,
        serde_json::json!({ "path": remote_path(path), "limit": 0 }),
    )
    .await
    .map_err(|err| tidy(err, path))?;
    // The daemon gives the entries' paths, rooted: the folder's is theirs, less their names.
    let here = listed
        .entries
        .first()
        .and_then(|entry| Path::new(&entry.path).parent())
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned());
    let is_repo = listed.entries.iter().any(|entry| name_of(&entry.path) == ".git");
    let mut folders: Vec<Subfolder> = listed
        .entries
        .into_iter()
        .filter(|entry| entry.is_dir && !name_of(&entry.path).starts_with('.'))
        .map(|entry| Subfolder {
            name: name_of(&entry.path).to_owned(),
            path: entry.path,
            is_repo: None,
        })
        .collect();
    sort_folders(&mut folders);
    Ok(Folder {
        path: here,
        folders,
        is_repo,
    })
}

/// By name, as a file manager has them: case aside.
fn sort_folders(folders: &mut [Subfolder]) {
    folders.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.name.cmp(&b.name))
    });
}

fn name_of(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

/// The folder a path is in, if it's in one: `None` at the root, and for the home folder where
/// it's only known as `~`.
pub fn parent_of(path: &str) -> Option<String> {
    let path = path.trim_end_matches('/');
    if path.is_empty() || path == "~" {
        return None;
    }
    let (parent, _) = path.rsplit_once('/')?;
    Some(if parent.is_empty() {
        "/".to_owned()
    } else {
        parent.to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, status: Status, folder: bool) -> Entry {
        Entry::new(path.to_owned(), status, folder)
    }

    #[test]
    fn reads_the_daemons_status() {
        let status: GitStatus = serde_json::from_str(
            r#"{"is_repo": true, "repo_root": "/r", "entries": [
                {"path": "/r/src/main.rs", "status": "modified"},
                {"path": "/r/new.rs", "status": "added"},
                {"path": "/r/gone.rs", "status": "deleted"},
                {"path": "/r/src/to.rs", "status": "renamed", "old_path": "/r/src/from.rs"},
                {"path": "/r/build", "status": "untracked"},
                {"path": "/r/src/notes.txt", "status": "untracked"},
                {"path": "/r/target", "status": "ignored"},
                {"path": "/r/odd.rs", "status": "unmerged"},
                {"path": "/r/lost.rs", "status": "renamed"}
            ]}"#,
        )
        .unwrap();
        let sorted = sort_status("/r", status.entries);
        assert_eq!(
            sorted.entries,
            [
                entry("src/main.rs", Status::Modified, false),
                entry("new.rs", Status::Added, false),
                entry("gone.rs", Status::Deleted, false),
                Entry::renamed("src/to.rs".into(), "src/from.rs".into()),
                entry("odd.rs", Status::Modified, false),
                entry("lost.rs", Status::Modified, false),
            ]
        );
        assert_eq!(sorted.untracked["/r"], ["build"]);
        assert_eq!(sorted.untracked["/r/src"], ["src/notes.txt"]);
        assert_eq!(sorted.ignored, HashSet::from(["target".to_owned()]));
    }

    #[test]
    fn marks_a_branchs_own_commits() {
        let log: GitLog = serde_json::from_str(
            r#"{"commits": [
                {"sha": "aaaaaaaaaa", "parents": ["bbbb", "cccc"], "author": {"name": "Ada"},
                 "time": 1700000000, "subject": "Fix: it", "body": "Because.\n\nMore.\n"},
                {"sha": "bbbb", "parents": [], "author": {"name": "Bo"}, "time": 1600000000, "subject": "First"}
            ], "more": true}"#,
        )
        .unwrap();
        let branch: GitBranch = serde_json::from_str(r#"{"base": "origin/main", "commits": ["aaaaaaaaaa"]}"#).unwrap();
        let listed = commits(log, branch);
        assert!(listed.more);
        assert_eq!(listed.base.as_deref(), Some("origin/main"));
        let [first, second] = &listed.list[..] else {
            panic!("two commits weren't listed");
        };
        assert_eq!((first.short(), first.parent.as_deref()), ("aaaaaaa", Some("bbbb")));
        assert_eq!(
            (first.author.as_str(), first.body.as_str()),
            ("Ada", "Because.\n\nMore.")
        );
        assert_eq!((second.parent.as_deref(), second.time), (None, 1600000000));
        assert_eq!((first.on_branch, second.on_branch), (true, false));

        // On the base itself, there's no branch of its own.
        let log: GitLog =
            serde_json::from_str(r#"{"commits": [{"sha": "bbbb", "author": {"name": "Bo"}, "subject": "First"}]}"#)
                .unwrap();
        let branch: GitBranch = serde_json::from_str(r#"{"base": "origin/main", "commits": null}"#).unwrap();
        assert_eq!(commits(log, branch).base, None);
    }

    #[test]
    fn entries_have_names_and_parents() {
        let nested = entry("src/app/main.rs", Status::Modified, false);
        assert_eq!((nested.name(), nested.parent()), ("main.rs", Some("src/app")));
        let top = entry("README.md", Status::Modified, false);
        assert_eq!((top.name(), top.parent()), ("README.md", None));
    }

    #[test]
    fn paths_are_from_home() {
        assert_eq!(remote_path("~/src/app"), "src/app");
        assert_eq!(remote_path("~"), "");
        assert_eq!(remote_path("/srv/app"), "/srv/app");
        assert_eq!(remote_path("src/app"), "src/app");
        assert_eq!(relative("/r", "/r/src/a.rs"), "src/a.rs");
        assert_eq!(relative("/r", "/r2/a.rs"), "/r2/a.rs");
    }

    #[test]
    fn errors_are_told_plainly() {
        let err = anyhow!("wamp.error.invalid_argument: stat /home/me/nope: no such file or directory");
        assert_eq!(tidy(err, "~/nope").to_string(), "~/nope doesn't exist");
        let err = anyhow!("wamp.error.operation_failed: the machine is offline");
        assert_eq!(tidy(err, "x").to_string(), "the machine is offline");
        assert_eq!(tidy(anyhow!("timed out"), "x").to_string(), "timed out");
    }

    #[test]
    fn binary_and_large_files_arent_compared() {
        let data = |text: &[u8]| Side::Data(text.to_vec());
        assert!(matches!(compare(data(b"a\0b"), data(b"a")), Content::Binary));
        assert!(matches!(compare(Side::Binary, Side::Absent), Content::Binary));
        assert!(matches!(
            compare(Side::Data(vec![b'a'; MAX_FILE + 1]), Side::Absent),
            Content::TooLarge
        ));
        assert!(matches!(compare(data(b"a\n"), Side::TooLarge), Content::TooLarge));
        let Content::Text(diff) = compare(data(b"a\n"), data(b"b\n")) else {
            panic!("text wasn't compared");
        };
        assert_eq!((diff.added, diff.removed), (1, 1));
        let Content::Text(diff) = compare(Side::Absent, data(b"a\nb\n")) else {
            panic!("a new file wasn't compared");
        };
        assert_eq!((diff.added, diff.removed), (2, 0));
    }

    #[test]
    fn a_folder_is_in_the_one_above_it() {
        assert_eq!(parent_of("/home/me/src").as_deref(), Some("/home/me"));
        assert_eq!(parent_of("/home/").as_deref(), Some("/"));
        assert_eq!(parent_of("/"), None);
        assert_eq!(parent_of("~"), None);
        assert_eq!(parent_of("~/src").as_deref(), Some("~"));
    }
}
