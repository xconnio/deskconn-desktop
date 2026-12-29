//! A machine's files, through the daemon's file procedures: on this machine as on the others.
//!
//! The daemon's own rename, copy and upload replace what has the name they're given, without
//! asking. Nothing here does: a name that's taken is refused, or another one is found.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::ops::Range;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use deskconn_daemon::{BoxStream, Daemon, Machine};
use deskconn_terminal::{Keys, exchange_keys, read_frame, write_frame};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;

/// How many of a folder's entries are listed at a time: a listing is one message, of 1 MiB at
/// most.
const PAGE: usize = 500;
/// How long a machine has to list a folder.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// How many links are followed to a folder, before they're taken to go in circles.
const LINKS: usize = 16;
/// How many names are tried for a copy, after its own.
const NAMES: usize = 1000;
/// The largest image that's shown: it's in memory whole.
pub const MAX_IMAGE: u64 = 100 * 1024 * 1024;
/// How much of a file is asked for at a time when it's read by parts: little, as none of it can be
/// used until it's all there.
const BLOCK: u64 = 64 * 1024;
/// How many of those are asked for ahead, at most.
const BLOCKS_AHEAD: usize = 64;
/// How long a stream is kept to read more by: the machine closes it after 30 seconds.
const STREAM_KEPT: Duration = Duration::from_secs(25);
/// How much of a file is encrypted at a time: with its encryption, it fits a frame.
const CHUNK: usize = 256 * 1024;
/// How many files and folders are made at a time: with the longest paths, they fit a frame.
const INIT_AT_ONCE: usize = 200;

const FILE_BROWSE: &str = "com.deskconn.file.browse";
const FILE_RENAME: &str = "com.deskconn.file.rename";
const FILE_COPY: &str = "com.deskconn.file.copy";
const FILE_DELETE: &str = "com.deskconn.file.delete";
const FILE_THUMBNAILS: &str = "com.deskconn.file.thumbnails";
const FILE_READ: &str = "com.deskconn.file.stream.read";
const FILE_INIT: &str = "com.deskconn.file.stream.init";
const FILE_WRITE: &str = "com.deskconn.file.stream.write";

/// What's in a folder, as the machine lists it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub is_dir: bool,
    /// A link, to a folder or to a file: the listing doesn't say which.
    #[serde(default)]
    pub is_symlink: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub size: u64,
    /// When it was changed, in the machine's time.
    #[serde(default)]
    pub mod_time: String,
    /// How many entries a folder has, if it could be read.
    #[serde(default)]
    pub item_count: Option<usize>,
    /// Its mode as Go writes it: its permissions, after letters for the rest, as "urwxr-xr-x".
    #[serde(default)]
    pub mode: String,
    /// "file", "directory", "symlink" or "other".
    #[serde(default, rename = "type")]
    pub kind: String,
}

/// How far a transfer is.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    /// All its bytes; 0 until they're known.
    pub total: AtomicU64,
    /// How many links, and other things that aren't files, are left out of a folder.
    pub left_out: AtomicUsize,
}

/// A file to be sent, or a folder and all that's in it.
pub struct Tree {
    /// The file, or the folder, and then what's in it, each folder before what's in that.
    pub items: Vec<Item>,
    /// How many links, and other things that aren't files, there are, which aren't sent: links in a
    /// folder may lead anywhere, even back to it.
    left_out: usize,
}

pub struct Item {
    /// Its path from the one sent, which has none: "/src/main.rs".
    pub rel: String,
    /// Where it is.
    pub path: PathBuf,
    pub size: u64,
    pub mode: u32,
    pub is_dir: bool,
}

impl Tree {
    fn is_dir(&self) -> bool {
        self.items.first().is_some_and(|item| item.is_dir)
    }

    pub fn files(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|item| !item.is_dir)
    }

    pub fn tell(&self, progress: &Progress) {
        let total = self.files().map(|file| file.size).sum();
        progress.total.store(total, Ordering::Relaxed);
        progress.left_out.store(self.left_out, Ordering::Relaxed);
    }
}

/// A folder's entries, folders first, by name: the first of them, and where the rest go on from.
#[derive(Debug, Deserialize)]
pub struct Listing {
    /// The folder's path, rooted.
    pub path: String,
    #[serde(default, rename = "parent_path")]
    pub parent: String,
    /// The user's home folder there.
    #[serde(default, rename = "home_path")]
    pub home: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub entries: Vec<Entry>,
    #[serde(default, rename = "next_cursor")]
    pub next: String,
    #[serde(default)]
    is_dir: bool,
    #[serde(default)]
    link_target: String,
    /// A file's size, and its mode and kind, as an entry has them.
    #[serde(default)]
    size: u64,
    #[serde(default)]
    mode: String,
    #[serde(default, rename = "type")]
    kind: String,
}

fn null_as_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Entry>, D::Error> {
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct StreamReply {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    error: String,
}

/// Lists the folder at path on machine, or the one a link there leads to: the home folder if it's
/// empty. It has at_least that many entries, if there are, to list as many as were shown.
pub async fn list(dir: &Path, machine: &Machine, path: &str, at_least: usize) -> Result<Listing> {
    let doing = format!("open {}", if path.is_empty() { "the home folder" } else { path });
    let listed = async {
        let daemon = Daemon::connect(dir).await?;
        let mut listing = follow(&daemon, machine, &remote_path(path), PAGE).await?;
        if !listing.is_dir {
            bail!("{} is a file, not a folder", listing.path);
        }
        while listing.entries.len() < at_least && !listing.next.is_empty() {
            let more = browse(&daemon, machine, &listing.path, &listing.next, PAGE).await?;
            listing.entries.extend(more.entries);
            listing.next = more.next;
        }
        Ok(listing)
    };
    in_time(listed).await.map_err(|err| tidy(err, machine, &doing))
}

/// What's at path, or where the links there lead to: with the first entries, if it's a folder.
async fn follow(daemon: &Daemon, machine: &Machine, path: &str, limit: usize) -> Result<Listing> {
    let mut path = path.to_owned();
    for _ in 0..LINKS {
        let listing = browse(daemon, machine, &path, "", limit).await?;
        if listing.link_target.is_empty() {
            return Ok(listing);
        }
        path = link_path(&listing.path, &listing.link_target);
    }
    bail!("too many links")
}

/// What's at a path, or where a link there leads.
#[derive(Clone, Debug)]
pub struct Stat {
    /// The path, rooted.
    pub path: String,
    /// Where the links there lead to; path without any.
    pub target: String,
    pub is_dir: bool,
    /// Whether it's a file, rather than a device or the like.
    pub is_file: bool,
    pub size: u64,
    pub mode: u32,
}

pub async fn stat(daemon: &Daemon, machine: &Machine, path: &str) -> Result<Stat> {
    let there = async {
        let first = browse(daemon, machine, &remote_path(path), "", 1).await?;
        let path = first.path.clone();
        let there = if first.link_target.is_empty() {
            first
        } else {
            follow(daemon, machine, &path, 1).await?
        };
        Ok(Stat {
            path,
            is_dir: there.is_dir,
            is_file: there.kind == "file",
            size: there.size,
            mode: permissions(&there.mode),
            target: there.path,
        })
    };
    in_time(there).await
}

/// Writes data to the file at path, a rooted one: a new file, or in place of what's there, if it may
/// be replaced. It's there whole, or as it was.
pub async fn write_file(dir: &Path, machine: &Machine, path: &str, data: &[u8], replace: bool) -> Result<()> {
    let daemon = Daemon::connect(dir).await?;
    let (path, mode) = match stat(&daemon, machine, path).await {
        Ok(_) if !replace => bail!("there's already a {} there", name_of(path)),
        Ok(there) if there.is_dir => bail!("it's a folder"),
        Ok(there) => (there.target, there.mode),
        Err(err) if is_missing(&err.to_string()) => (path.to_owned(), 0o644),
        Err(err) => return Err(err),
    };
    let folder = parent_of(&path).context("that isn't a file's path")?;
    check_name(&folder, name_of(&path))?;
    let temporary = temporary_name();
    let tree = Tree {
        items: vec![Item {
            rel: String::new(),
            path: PathBuf::new(),
            size: data.len() as u64,
            mode,
            is_dir: false,
        }],
        left_out: 0,
    };
    let progress = Progress::default();
    let written = async {
        send(dir, machine, &tree, data, &folder, &temporary, &progress).await?;
        if !replace {
            refuse_taken(&daemon, machine, &path).await?;
        }
        rename_to(&daemon, machine, &join(&folder, &temporary), &path).await
    };
    let written = unless_stalled(LIST_TIMEOUT, || progress.done.load(Ordering::Relaxed), written).await;
    if written.is_err() {
        let _ = in_time(remove(&daemon, machine, &join(&folder, &temporary))).await;
    }
    written
}

/// Lists more of the folder at path, from where its listing left off.
pub async fn list_more(dir: &Path, machine: &Machine, path: &str, next: &str) -> Result<Listing> {
    let listed = async {
        let daemon = Daemon::connect(dir).await?;
        browse(&daemon, machine, path, next, PAGE).await
    };
    in_time(listed)
        .await
        .map_err(|err| tidy(err, machine, &format!("list the rest of {path}")))
}

/// The thumbnails, as JPEGs, of the images, videos and PDFs at paths that have one.
pub async fn thumbnails(dir: &Path, machine: &Machine, paths: &[String]) -> Result<HashMap<String, Vec<u8>>> {
    let made = async {
        let daemon = Daemon::connect(dir).await?;
        let made = call(&daemon, machine, FILE_THUMBNAILS, json!({ "paths": paths })).await?;
        let made: HashMap<String, String> = serde_json::from_slice(&made).context("read the thumbnails")?;
        let decoded = made.into_iter().map(|(path, jpeg)| Ok((path, STANDARD.decode(jpeg)?)));
        decoded.collect()
    };
    in_time(made).await
}

/// Does work on a machine, for as long as it gets on: done, which says how far it has, isn't to stay
/// the same for longer than stalled.
pub async fn unless_stalled<T>(
    stalled: Duration,
    done: impl Fn() -> u64,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let stops = async {
        let (mut before, mut since) = (done(), Instant::now());
        while since.elapsed() < stalled {
            tokio::time::sleep(stalled / 20).await;
            let now = done();
            if now != before {
                (before, since) = (now, Instant::now());
            }
        }
    };
    tokio::select! {
        biased;
        worked = work => worked,
        () = stops => bail!("the machine stopped answering"),
    }
}

async fn in_time<T>(listing: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(LIST_TIMEOUT, listing)
        .await
        .unwrap_or_else(|_| Err(anyhow!("the machine didn't answer")))
}

/// Makes a folder of name in the folder at parent.
pub async fn create_folder(dir: &Path, machine: &Machine, parent: &str, name: &str) -> Result<()> {
    let created = async {
        check_name(parent, name)?;
        let daemon = Daemon::connect(dir).await?;
        refuse_taken(&daemon, machine, &join(parent, name)).await?;
        let folder = json!({ "rel_path": name, "size": 0, "mode": 0o755, "is_dir": true });
        init(&daemon, machine, parent, &[folder]).await
    };
    created
        .await
        .map_err(|err| tidy(err, machine, &format!("create {name}")))
}

/// Gives the file or folder at path another name, where it is.
pub async fn rename(dir: &Path, machine: &Machine, path: &str, name: &str) -> Result<()> {
    let renamed = async {
        check_name(path, name)?;
        let to = join(&parent_of(path).context("the top folder has no name")?, name);
        let daemon = Daemon::connect(dir).await?;
        refuse_taken(&daemon, machine, &to).await?;
        rename_to(&daemon, machine, path, &to).await
    };
    renamed
        .await
        .map_err(|err| tidy(err, machine, &format!("rename {}", name_of(path))))
}

/// Whether moving entry into folder would do anything, and can: it's not there already, and the
/// folder isn't the entry, or in it.
pub fn can_move(entry: &Entry, folder: &str) -> bool {
    parent_of(&entry.path).as_deref() != Some(folder) && !is_within(folder, &entry.path)
}

/// Copies entry into folder, or moves it there, by another name if its own is taken.
pub async fn put(dir: &Path, machine: &Machine, entry: &Entry, folder: &str, moved: bool) -> Result<()> {
    let put = async {
        if moved && parent_of(&entry.path).as_deref() == Some(folder) {
            return Ok(());
        }
        if entry.is_dir && is_within(folder, &entry.path) {
            bail!("a folder can't go into itself");
        }
        let daemon = Daemon::connect(dir).await?;
        let to = free_path(&daemon, machine, folder, &entry.name, entry.is_dir).await?;
        if moved {
            return rename_to(&daemon, machine, &entry.path, &to).await;
        }
        call(&daemon, machine, FILE_COPY, json!({ "src": entry.path, "dst": to })).await?;
        Ok(())
    };
    let doing = format!("{} {}", if moved { "move" } else { "copy" }, entry.name);
    put.await.map_err(|err| tidy(err, machine, &doing))
}

/// Deletes the file at path, or the folder and all that's in it.
pub async fn delete(dir: &Path, machine: &Machine, path: &str) -> Result<()> {
    let deleted = async {
        let daemon = Daemon::connect(dir).await?;
        remove(&daemon, machine, path).await
    };
    deleted
        .await
        .map_err(|err| tidy(err, machine, &format!("delete {}", name_of(path))))
}

/// Uploads the file or folder at local into folder, by another name if its own is taken, telling
/// progress, until it's cancelled, as by dropping the sender.
pub async fn upload(
    dir: &Path,
    machine: &Machine,
    local: &Path,
    folder: &str,
    progress: &Progress,
    cancelled: oneshot::Receiver<()>,
) -> Result<()> {
    let name = local.file_name().context("not a file")?.to_string_lossy();
    let sent = place(dir, machine, folder, &name, cancelled, |temporary| async move {
        let tree = local_tree(local)?;
        tree.tell(progress);
        let (mut out, input) = tokio::io::duplex(CHUNK);
        let read = async {
            for item in tree.files() {
                let reading = || format!("read {}", item.path.display());
                let file = tokio::fs::File::open(&item.path).await.with_context(reading)?;
                let read = tokio::io::copy(&mut file.take(item.size), &mut out).await?;
                if read < item.size {
                    bail!("{} changed while it was read", item.path.display());
                }
            }
            Ok(())
        };
        // Reading is first, for its error to be the one told: sending fails for want of it.
        tokio::try_join!(
            biased;
            read,
            send(dir, machine, &tree, input, folder, &temporary, progress)
        )?;
        Ok(tree.is_dir())
    });
    sent.await
        .map_err(|err| tidy(err, machine, &format!("upload to {folder}")))
}

/// Copies the file or folder of entry on machine from into folder on machine to, as an upload does.
/// It goes through this machine, but isn't kept on it.
pub async fn copy_across(
    dir: &Path,
    from: &Machine,
    entry: &Entry,
    to: &Machine,
    folder: &str,
    progress: &Progress,
    cancelled: oneshot::Receiver<()>,
) -> Result<()> {
    let sent = place(dir, to, folder, &entry.name, cancelled, |temporary| async move {
        let doing = format!("read {}", entry.name);
        let tree = machine_tree(dir, from, entry).await;
        let tree = tree.map_err(|err| tidy(err, from, &doing))?;
        tree.tell(progress);
        let (mut out, input) = tokio::io::duplex(CHUNK);
        let read = async {
            let read = read_tree(dir, from, &tree, &mut out).await;
            read.map_err(|err| tidy(err, from, &doing))
        };
        tokio::try_join!(
            biased;
            read,
            send(dir, to, &tree, input, folder, &temporary, progress)
        )?;
        Ok(tree.is_dir())
    });
    sent.await
        .map_err(|err| tidy(err, to, &format!("copy to {}", to.label())))
}

/// The file or folder at path on this computer, or the one a link there leads to.
fn local_tree(path: &Path) -> Result<Tree> {
    let mut tree = Tree {
        items: Vec::new(),
        left_out: 0,
    };
    let mut left = vec![(String::new(), path.to_owned())];
    while let Some((rel, path)) = left.pop() {
        let reading = || format!("read {}", path.display());
        let metadata = if rel.is_empty() {
            std::fs::metadata(&path)
        } else {
            std::fs::symlink_metadata(&path)
        };
        let metadata = metadata.with_context(reading)?;
        if metadata.is_dir() {
            for entry in std::fs::read_dir(&path).with_context(reading)? {
                let entry = entry.with_context(reading)?;
                left.push((format!("{rel}/{}", entry.file_name().to_string_lossy()), entry.path()));
            }
        } else if !metadata.is_file() {
            if rel.is_empty() {
                bail!("it isn't a file or a folder");
            }
            tree.left_out += 1;
            continue;
        }
        tree.items.push(Item {
            rel,
            path,
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            mode: metadata.permissions().mode(),
            is_dir: metadata.is_dir(),
        });
    }
    Ok(tree)
}

/// The file or folder of entry on machine, or the one it leads to, as it is now: it may have changed
/// since it was listed.
pub async fn machine_tree(dir: &Path, machine: &Machine, entry: &Entry) -> Result<Tree> {
    let daemon = Daemon::connect(dir).await?;
    let top = follow(&daemon, machine, &entry.path, 1).await?;
    if !top.is_dir && top.kind != "file" {
        bail!("it isn't a file or a folder");
    }
    let item = |rel: String, path: String, size: u64, mode: &str, is_dir: bool| Item {
        rel,
        path: path.into(),
        size: if is_dir { 0 } else { size },
        mode: permissions(mode),
        is_dir,
    };
    let mut tree = Tree {
        items: vec![item(String::new(), top.path.clone(), top.size, &top.mode, top.is_dir)],
        left_out: 0,
    };
    let mut left = Vec::new();
    if top.is_dir {
        left.push((String::new(), top.path));
    }
    while let Some((above, path)) = left.pop() {
        let mut next = String::new();
        loop {
            let listing = browse(&daemon, machine, &path, &next, PAGE).await?;
            for entry in listing.entries {
                if !entry.is_dir && entry.kind != "file" {
                    tree.left_out += 1;
                    continue;
                }
                // It's to be a path elsewhere, and the name is the machine's word.
                check_name("/", &entry.name)?;
                let rel = format!("{above}/{}", entry.name);
                if entry.is_dir {
                    left.push((rel.clone(), entry.path.clone()));
                }
                tree.items
                    .push(item(rel, entry.path, entry.size, &entry.mode, entry.is_dir));
            }
            next = listing.next;
            if next.is_empty() {
                break;
            }
        }
    }
    Ok(tree)
}

/// Writes the files of tree, on machine, to out, one after the other.
///
/// They're read on a stream of their own, which ends as it's cancelled. The daemon's call to read a
/// file shares the connection to the machine: cancelled, what was on its way holds up all that's
/// after it.
async fn read_tree(dir: &Path, machine: &Machine, tree: &Tree, out: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
    let files = tree
        .files()
        .map(|file| (file.path.to_string_lossy().into(), 0..file.size));
    let files = files.collect();
    Arc::new(FileReader::new(dir, machine, String::new()))
        .read_files(files, out)
        .await
}

/// Puts a file or folder in folder as name, or another name if that's taken, until it's cancelled.
/// send sends it there, by the name it's given, and says whether it's a folder.
///
/// It goes by a name of its own until it's whole: the machine makes room for all of it first, so
/// one cut short would look whole.
async fn place<F: Future<Output = Result<bool>>>(
    dir: &Path,
    machine: &Machine,
    folder: &str,
    name: &str,
    cancelled: oneshot::Receiver<()>,
    send: impl FnOnce(String) -> F,
) -> Result<()> {
    // It's to be a path there, and the name may be another machine's word.
    check_name(folder, name)?;
    let temporary = temporary_name();
    let sent = async {
        let is_dir = send(temporary.clone()).await?;
        let daemon = Daemon::connect(dir).await?;
        let to = free_path(&daemon, machine, folder, name, is_dir).await?;
        rename_to(&daemon, machine, &join(folder, &temporary), &to).await
    };
    let sent = tokio::select! {
        // First, for one cancelled as it waited to start not to.
        biased;
        _ = cancelled => Err(anyhow!("cancelled")),
        sent = sent => sent,
    };
    if sent.is_err() {
        // On another connection: the one it was sent on went with it, which is what stops it.
        if let Ok(daemon) = Daemon::connect(dir).await {
            let _ = remove(&daemon, machine, &join(folder, &temporary)).await;
        }
    }
    sent
}

/// Makes what's in tree in folder, as name, and writes its files from input, which has them one after
/// the other.
async fn send(
    dir: &Path,
    machine: &Machine,
    tree: &Tree,
    mut input: impl AsyncRead + Unpin,
    folder: &str,
    name: &str,
    progress: &Progress,
) -> Result<()> {
    let daemon = Daemon::connect(dir).await?;
    let mut entries = Vec::new();
    for item in &tree.items {
        if let Some((_, name)) = item.rel.rsplit_once('/') {
            check_name(folder, name)?;
        }
        // Its owner's to write, as the machine opens it again to write it.
        let mode = item.mode & 0o777 | if item.is_dir { 0o700 } else { 0o200 };
        entries.push(json!({
            "rel_path": format!("{name}{}", item.rel), "size": item.size, "mode": mode, "is_dir": item.is_dir,
        }));
    }
    for entries in entries.chunks(INIT_AT_ONCE) {
        init(&daemon, machine, folder, entries).await?;
    }
    if tree.files().all(|file| file.size == 0) {
        return Ok(());
    }
    // Each chunk is a request of its own, as the machine gives each 30 seconds to come. They're sent
    // one after the other, without waiting for the machine to answer, which would take a trip each.
    let sent = daemon.with_stream(&machine.realm, FILE_WRITE, |mut stream| async move {
        let keys = exchange_keys(&mut stream).await?;
        let (mut answers, mut out) = tokio::io::split(stream);
        let write = async {
            let mut chunk = vec![0; CHUNK];
            // Folders have no size.
            for file in &tree.items {
                for offset in (0..file.size).step_by(CHUNK) {
                    let length = (file.size - offset).min(CHUNK as u64);
                    let request = json!({
                        "op": "write", "path": folder, "rel_path": format!("{name}{}", file.rel), "offset": offset,
                        "length": length, "target_is_dir_hint": true,
                    });
                    let bytes = &mut chunk[..length as usize];
                    input.read_exact(bytes).await.context("read the file")?;
                    write_frame(&mut out, &keys.encrypt(&serde_json::to_vec(&request)?)?).await?;
                    write_frame(&mut out, &keys.encrypt(bytes)?).await?;
                }
            }
            anyhow::Ok(())
        };
        let confirm = async {
            for file in &tree.items {
                for offset in (0..file.size).step_by(CHUNK) {
                    // As it's opened, and once it's written.
                    read_reply(&mut answers, &keys).await?;
                    read_reply(&mut answers, &keys).await?;
                    let length = (file.size - offset).min(CHUNK as u64);
                    progress.done.fetch_add(length, Ordering::Relaxed);
                }
            }
            anyhow::Ok(())
        };
        // The machine's answer is first, for it to be the error told: writing fails for it.
        tokio::try_join!(biased; confirm, write)?;
        Ok(())
    });
    sent.await
}

/// Makes entries in folder: folders, and files of their size, to be written.
async fn init(daemon: &Daemon, machine: &Machine, folder: &str, entries: &[serde_json::Value]) -> Result<()> {
    let request = json!({ "op": "init", "path": folder, "entries": entries, "target_is_dir_hint": true });
    let request = serde_json::to_vec(&request)?;
    daemon
        .with_stream(&machine.realm, FILE_INIT, |mut stream| async move {
            let keys = exchange_keys(&mut stream).await?;
            write_frame(&mut stream, &keys.encrypt(&request)?).await?;
            read_reply(&mut stream, &keys).await
        })
        .await
}

async fn read_reply<S: AsyncRead + Unpin>(stream: &mut S, keys: &Keys) -> Result<()> {
    let reply: StreamReply = serde_json::from_slice(&keys.decrypt(&read_frame(stream).await?)?)?;
    if !reply.ok {
        bail!("{}", reply.error);
    }
    Ok(())
}

/// Downloads the file or folder of entry to local, once it's whole, telling progress, until it's
/// cancelled, as by dropping the sender. It replaces a file that's there, but not a folder.
pub async fn download(
    dir: &Path,
    machine: &Machine,
    entry: &Entry,
    local: &Path,
    progress: &Progress,
    cancelled: oneshot::Receiver<()>,
) -> Result<()> {
    let temporary = local.with_file_name(temporary_name());
    let received = async {
        let tree = machine_tree(dir, machine, entry).await?;
        tree.tell(progress);
        let writing = || format!("write {}", local.display());
        let (mut out, input) = tokio::io::duplex(CHUNK);
        // Reading keeps its end open, so writing only ends once it has it all, or as reading fails.
        tokio::try_join!(read_tree(dir, machine, &tree, &mut out), async {
            write_tree(&tree, input, &temporary, progress)
                .await
                .with_context(writing)
        })?;
        if let [file] = &tree.items[..]
            && !file.is_dir
            && file.size == 0
        {
            // Those in /proc say they're empty, but aren't: they're read to their end, and small.
            let mut to = std::fs::File::create(&temporary).with_context(writing)?;
            let daemon = Daemon::connect(dir).await?;
            daemon
                .read_file_chunks(&machine.realm, &entry.path, |chunk| {
                    progress.done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                    to.write_all(&chunk).with_context(writing)
                })
                .await?;
        }
        std::fs::rename(&temporary, local).with_context(writing)
    };
    let received = tokio::select! {
        biased;
        _ = cancelled => Err(anyhow!("cancelled")),
        received = received => received,
    };
    if received.is_err() {
        let _ = std::fs::remove_file(&temporary).or_else(|_| std::fs::remove_dir_all(&temporary));
    }
    received.map_err(|err| tidy(err, machine, &format!("download {}", entry.name)))
}

/// Makes what's in tree at path on this computer, its files from input, which has them one after the
/// other.
async fn write_tree(tree: &Tree, mut input: impl AsyncRead + Unpin, path: &Path, progress: &Progress) -> Result<()> {
    let mut chunk = vec![0; CHUNK];
    for item in &tree.items {
        let to = path.join(item.rel.trim_start_matches('/'));
        // A path of nothing joined ends in a separator, which a file's can't.
        let to = if item.rel.is_empty() { path } else { &to };
        if item.is_dir {
            std::fs::DirBuilder::new().mode(item.mode & 0o777 | 0o700).create(to)?;
            continue;
        }
        let mut options = std::fs::OpenOptions::new();
        let mut file = options
            .write(true)
            .create_new(true)
            .mode(item.mode & 0o777 | 0o600)
            .open(to)?;
        let mut left = item.size;
        while left > 0 {
            let length = left.min(CHUNK as u64) as usize;
            input.read_exact(&mut chunk[..length]).await?;
            file.write_all(&chunk[..length])?;
            left -= length as u64;
            progress.done.fetch_add(length as u64, Ordering::Relaxed);
        }
    }
    Ok(())
}

/// Reads an image, whole.
pub async fn read_image(dir: &Path, machine: &Machine, entry: &Entry) -> Result<Vec<u8>> {
    let read = async {
        // On a stream of its own, which ends if the image is closed first: what's on its way then
        // doesn't hold up what's read next, as it does by the daemon's call to read a file.
        let reader = FileReader::open(dir, machine, entry).await?;
        let mut data = Vec::new();
        reader.read(0..entry.size, &mut data).await?;
        Ok(data)
    };
    read.await
        .map_err(|err| tidy(err, machine, &format!("open {}", entry.name)))
}

/// A file read a part at a time, from anywhere in it, by streams that are kept for the next part:
/// to open one takes several trips to the machine.
pub struct FileReader {
    dir: PathBuf,
    machine: Machine,
    path: String,
    idle: Mutex<Vec<ReadStream>>,
}

impl FileReader {
    pub fn new(dir: &Path, machine: &Machine, path: String) -> Self {
        Self {
            dir: dir.to_owned(),
            machine: machine.clone(),
            path,
            idle: Mutex::default(),
        }
    }

    /// A reader of the file of entry, once its first byte is read, to know that it can be.
    pub async fn open(dir: &Path, machine: &Machine, entry: &Entry) -> Result<Arc<Self>> {
        let reader = Arc::new(Self::new(dir, machine, entry.path.clone()));
        reader
            .read(0..entry.size.min(1), &mut tokio::io::sink())
            .await
            .map_err(|err| tidy(err, machine, &format!("open {}", entry.name)))?;
        Ok(reader)
    }

    /// Writes a range of the file's bytes to out, as they come.
    pub async fn read(self: &Arc<Self>, range: Range<u64>, out: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
        self.read_path(&self.path, range, out).await
    }

    /// Writes a range of the bytes of the file at path to out, as they come.
    pub async fn read_path(
        self: &Arc<Self>,
        path: &str,
        range: Range<u64>,
        out: &mut (impl AsyncWrite + Unpin),
    ) -> Result<()> {
        self.read_files(vec![(path.into(), range)], out).await
    }

    /// Writes a range of the bytes of each of files, by its path, to out, as they come. The next
    /// ones are asked for before the last have come, for small ones not to take a trip each.
    async fn read_files(
        self: &Arc<Self>,
        files: Vec<(Arc<str>, Range<u64>)>,
        out: &mut (impl AsyncWrite + Unpin),
    ) -> Result<()> {
        let mut blocks = files.into_iter().flat_map(|(path, range)| {
            let end = range.end;
            range.step_by(BLOCK as usize).map(move |offset| Block {
                path: path.clone(),
                offset,
                length: BLOCK.min(end - offset),
            })
        });
        let Some(first) = blocks.next() else {
            return Ok(());
        };
        // Those to ask for before the rest.
        let mut again = VecDeque::from([first]);
        let kept = {
            let mut idle = self.idle.lock().unwrap();
            idle.retain(|stream| stream.used.elapsed() < STREAM_KEPT);
            idle.pop()
        };
        let mut may_fail = kept.is_some();
        let mut stream = match kept {
            Some(stream) => stream,
            None => ReadStream::open(&self.dir, &self.machine).await?,
        };
        loop {
            match stream.next(&mut again, &mut blocks).await {
                Ok(Some(block)) => {
                    if let Err(err) = out.write_all(&block).await {
                        // Whoever read it has gone, mostly to read another part.
                        let reader = self.clone();
                        tokio::spawn(async move {
                            while !stream.asked.is_empty() {
                                stream.receive().await?;
                            }
                            reader.keep(stream);
                            anyhow::Ok(())
                        });
                        return Err(err.into());
                    }
                    may_fail = true;
                }
                Ok(None) => break,
                // The machine closes a stream that's left alone, as while a video is paused.
                Err(_) if may_fail => {
                    let asked = std::mem::take(&mut stream.asked).into_iter();
                    again = asked.map(|(block, _)| block).chain(again).collect();
                    stream = ReadStream::open(&self.dir, &self.machine).await?;
                    may_fail = false;
                }
                Err(err) => return Err(err),
            }
        }
        self.keep(stream);
        Ok(())
    }

    fn keep(&self, mut stream: ReadStream) {
        stream.used = Instant::now();
        self.idle.lock().unwrap().push(stream);
    }
}

/// A part of a file, that's asked for at once.
struct Block {
    path: Arc<str>,
    offset: u64,
    length: u64,
}

/// A stream that a machine sends blocks of files on, in the order they're asked for.
struct ReadStream {
    stream: BoxStream,
    keys: Keys,
    /// The connection the stream is on.
    _daemon: Daemon,
    /// The blocks asked for that are still to come, and when each was asked for.
    asked: VecDeque<(Block, Instant)>,
    /// How many blocks are asked for ahead: enough to keep the way there busy, but no more, as
    /// those on their way hold up what's read after them.
    ahead: usize,
    /// When that was last changed: blocks asked for before don't tell how it does.
    changed: Instant,
    /// The least time a block took.
    quickest: Duration,
    used: Instant,
}

impl ReadStream {
    async fn open(dir: &Path, machine: &Machine) -> Result<Self> {
        let daemon = Daemon::connect(dir).await?;
        let mut stream = daemon.open_stream(&machine.realm, FILE_READ).await?;
        Ok(Self {
            keys: exchange_keys(&mut stream).await?,
            stream,
            _daemon: daemon,
            asked: VecDeque::new(),
            ahead: 4,
            changed: Instant::now(),
            quickest: Duration::MAX,
            used: Instant::now(),
        })
    }

    /// The bytes of the next block, of those asked for already, then again, then blocks, if there's
    /// one.
    async fn next(
        &mut self,
        again: &mut VecDeque<Block>,
        blocks: &mut impl Iterator<Item = Block>,
    ) -> Result<Option<Vec<u8>>> {
        while self.asked.len() < self.ahead
            && let Some(block) = again.pop_front().or_else(|| blocks.next())
        {
            let request = json!({ "op": "read", "path": &*block.path, "offset": block.offset, "length": block.length });
            // First, for it to be asked for again if this fails.
            self.asked.push_back((block, Instant::now()));
            let request = self.keys.encrypt(&serde_json::to_vec(&request)?)?;
            write_frame(&mut self.stream, &request).await?;
        }
        if self.asked.is_empty() {
            return Ok(None);
        }
        self.receive().await.map(Some)
    }

    async fn receive(&mut self) -> Result<Vec<u8>> {
        let (block, asked) = self.asked.front().context("no block was asked for")?;
        let (length, asked) = (block.length, *asked);
        read_reply(&mut self.stream, &self.keys).await?;
        let mut bytes = Vec::new();
        while (bytes.len() as u64) < length {
            bytes.extend(self.keys.decrypt(&read_frame(&mut self.stream).await?)?);
        }
        self.asked.pop_front();
        let took = asked.elapsed();
        self.quickest = self.quickest.min(took);
        if asked >= self.changed {
            self.ahead = blocks_ahead(self.ahead, took, self.quickest);
            self.changed = Instant::now();
        }
        Ok(bytes)
    }
}

/// How many blocks to ask for ahead after one took this long: more until they wait for each other.
fn blocks_ahead(ahead: usize, took: Duration, quickest: Duration) -> usize {
    if took < quickest * 2 + Duration::from_millis(100) {
        (ahead + ahead / 2).min(BLOCKS_AHEAD)
    } else {
        (ahead - ahead / 4).max(2)
    }
}

/// The permissions in a mode as Go writes it: its last nine letters.
fn permissions(mode: &str) -> u32 {
    let start = mode.len().saturating_sub(9);
    let bits = mode.as_bytes()[start..].iter();
    bits.fold(0, |mode, &bit| mode << 1 | u32::from(bit != b'-'))
}

/// A name for a file until it's whole, which no other has.
fn temporary_name() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    format!(
        ".deskconn-{}-{}-{}.part",
        std::process::id(),
        now.as_nanos(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    )
}

async fn browse(daemon: &Daemon, machine: &Machine, path: &str, cursor: &str, limit: usize) -> Result<Listing> {
    let request = json!({ "path": path, "cursor": cursor, "limit": limit });
    let listing = call(daemon, machine, FILE_BROWSE, request).await?;
    serde_json::from_slice(&listing).context("read the folder's listing")
}

async fn rename_to(daemon: &Daemon, machine: &Machine, from: &str, to: &str) -> Result<()> {
    let request = json!({ "old_path": from, "new_path": to });
    call(daemon, machine, FILE_RENAME, request).await.map_err(|err| {
        // The machine only renames, which can't take a file to another disk.
        if err.to_string().contains("cross-device link") {
            anyhow!("it's on another disk: copy it there, then delete it here")
        } else {
            err
        }
    })?;
    Ok(())
}

async fn remove(daemon: &Daemon, machine: &Machine, path: &str) -> Result<()> {
    call(daemon, machine, FILE_DELETE, json!({ "path": path })).await?;
    Ok(())
}

pub async fn call(daemon: &Daemon, machine: &Machine, procedure: &str, request: serde_json::Value) -> Result<Vec<u8>> {
    daemon
        .call(&machine.realm, procedure, &serde_json::to_vec(&request)?)
        .await
}

/// Whether there's something at path.
async fn exists(daemon: &Daemon, machine: &Machine, path: &str) -> Result<bool> {
    match browse(daemon, machine, path, "", 1).await {
        Ok(_) => Ok(true),
        Err(err) if is_missing(&err.to_string()) => Ok(false),
        // It's there, but it can't be read.
        Err(err) if plain(&err.to_string()).starts_with("open ") => Ok(true),
        Err(err) => Err(err),
    }
}

// ponytail: on a disk that ignores case, as macOS's do, this refuses to change only a name's
// case, as the name's own file has it. Going by another name first would do it.
async fn refuse_taken(daemon: &Daemon, machine: &Machine, path: &str) -> Result<()> {
    if exists(daemon, machine, path).await? {
        bail!("there's already a {} there", name_of(path));
    }
    Ok(())
}

/// A path in folder for name, with a number after it if it's taken.
async fn free_path(daemon: &Daemon, machine: &Machine, folder: &str, name: &str, is_dir: bool) -> Result<String> {
    for number in 1..=NAMES {
        let path = join(folder, &numbered(name, number, is_dir));
        if !exists(daemon, machine, &path).await? {
            return Ok(path);
        }
    }
    bail!("there are too many of {name} there")
}

/// "notes.txt" as "notes (2).txt", from 2 on.
fn numbered(name: &str, number: usize, is_dir: bool) -> String {
    if number < 2 {
        return name.to_owned();
    }
    let (stem, extension) = name.split_at(stem_length(name, is_dir));
    format!("{stem} ({number}){extension}")
}

/// Where a file's extension starts in its name; a folder has none.
pub fn stem_length(name: &str, is_dir: bool) -> usize {
    match name.rfind('.') {
        Some(at) if at > 0 && !is_dir => at,
        _ => name.len(),
    }
}

/// Refuses a name that'd lead out of the folder it's for. sibling is a path on the machine.
pub fn check_name(sibling: &str, name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains(separator(sibling)) {
        bail!("that isn't a name for a file or folder");
    }
    Ok(())
}

/// What's between the names in a path of the machine's: Windows' paths have a drive, or a host.
fn separator(path: &str) -> char {
    let drive = path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic();
    if drive || path.starts_with("\\\\") { '\\' } else { '/' }
}

pub fn join(folder: &str, name: &str) -> String {
    let separator = separator(folder);
    format!("{}{separator}{name}", folder.trim_end_matches(separator))
}

pub fn name_of(path: &str) -> &str {
    let separator = separator(path);
    match path.trim_end_matches(separator).rsplit(separator).next() {
        Some(name) if !name.is_empty() => name,
        _ => path,
    }
}

/// The folder a rooted path is in; None at the top.
pub fn parent_of(path: &str) -> Option<String> {
    let separator = separator(path);
    let (parent, name) = path.trim_end_matches(separator).rsplit_once(separator)?;
    if name.is_empty() {
        return None;
    }
    // The top folder keeps its separator.
    Some(if parent.is_empty() || parent.ends_with(':') {
        format!("{parent}{separator}")
    } else {
        parent.to_owned()
    })
}

/// Whether path is folder, or in it.
fn is_within(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(separator(folder)))
}

/// Where the link at path leads, from what it says: the machine sees to any `..`.
fn link_path(path: &str, target: &str) -> String {
    if target.starts_with(['/', '\\']) || separator(target) == '\\' {
        return target.to_owned();
    }
    join(&parent_of(path).unwrap_or_default(), target)
}

/// A path as the daemon takes it: rooted, or from the home folder.
fn remote_path(path: &str) -> String {
    let path = path.trim();
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.trim_start_matches('/').to_owned(),
        _ => path.to_owned(),
    }
}

/// A daemon's error without its URI.
fn plain(message: &str) -> &str {
    match message.strip_prefix("wamp.error.") {
        Some(rest) => rest.split_once(": ").map_or(rest, |(_, rest)| rest),
        None => message,
    }
}

pub fn is_missing(message: &str) -> bool {
    // As Unix says it, and Windows.
    message.contains("no such file or directory") || message.contains("cannot find the")
}

/// Says what kept from doing something on machine, in plain words where it's known.
pub fn tidy(err: anyhow::Error, machine: &Machine, doing: &str) -> anyhow::Error {
    let message = format!("{err:#}");
    let message = plain(&message);
    let machine = machine.label();
    if message.contains("machine is offline") || message.contains("no_such_realm") {
        anyhow!("{machine} is offline")
    } else if message.contains("no_such_procedure") || message.contains("files is disabled") {
        anyhow!("The Files app is turned off on {machine}")
    } else if [
        "permission denied",
        "not permitted",
        "Permission denied",
        "Access is denied",
    ]
    .iter()
    .any(|denied| message.contains(denied))
    {
        anyhow!("You don't have permission to {doing}")
    } else if is_missing(message) {
        anyhow!("Couldn't {doing}: it doesn't exist")
    } else {
        anyhow!("Couldn't {doing}: {message}")
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use deskconn_daemon::{config_dir, machines};

    #[tokio::test]
    async fn work_goes_on_until_it_stalls() {
        let done = AtomicU64::new(0);
        let work = async {
            for _ in 0..6 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                done.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        };
        let stalled = Duration::from_millis(200);
        let worked = unless_stalled(stalled, || done.load(Ordering::Relaxed), work).await;
        assert!(worked.is_ok());
        let never = std::future::pending::<Result<()>>();
        assert!(unless_stalled(stalled, || 0, never).await.is_err());
    }

    #[test]
    fn paths_are_the_machines() {
        assert_eq!(join("/home/me", "a"), "/home/me/a");
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("C:\\", "a"), "C:\\a");
        assert_eq!(parent_of("/home/me").as_deref(), Some("/home"));
        assert_eq!(parent_of("/home").as_deref(), Some("/"));
        assert_eq!(parent_of("/"), None);
        assert_eq!(parent_of("C:\\Users").as_deref(), Some("C:\\"));
        assert_eq!(parent_of("C:\\"), None);
        assert_eq!(name_of("/home/me/"), "me");
        assert_eq!(name_of("/"), "/");
        // A backslash is only a character of a name there.
        assert_eq!(name_of("/home/a\\b"), "a\\b");
        assert_eq!(remote_path("~/src"), "src");
        assert_eq!(remote_path("~"), "");
        assert_eq!(remote_path("/etc"), "/etc");
    }

    #[test]
    fn links_lead_from_where_they_are() {
        assert_eq!(link_path("/home/me/link", "../you"), "/home/me/../you");
        assert_eq!(link_path("/home/me/link", "/etc"), "/etc");
    }

    #[test]
    fn a_folder_is_within_itself_but_not_its_namesakes() {
        assert!(is_within("/a/b", "/a/b"));
        assert!(is_within("/a/b/c", "/a/b"));
        assert!(!is_within("/a/bc", "/a/b"));
    }

    #[test]
    fn items_move_only_to_where_they_are_not() {
        let entry: Entry = serde_json::from_value(json!({ "name": "b", "path": "/a/b" })).unwrap();
        assert!(can_move(&entry, "/a/c") && can_move(&entry, "/") && can_move(&entry, "/a/bc"));
        assert!(!can_move(&entry, "/a") && !can_move(&entry, "/a/b") && !can_move(&entry, "/a/b/c"));
    }

    #[test]
    fn permissions_are_read_from_modes() {
        assert_eq!(permissions("-rwxr-x--x"), 0o751);
        assert_eq!(permissions("urw-r--r--"), 0o644);
        assert_eq!(permissions(""), 0);
    }

    #[test]
    fn taken_names_are_numbered_before_the_extension() {
        assert_eq!(numbered("notes.txt", 1, false), "notes.txt");
        assert_eq!(numbered("notes.txt", 2, false), "notes (2).txt");
        assert_eq!(numbered(".bashrc", 2, false), ".bashrc (2)");
        assert_eq!(numbered("v1.2", 3, true), "v1.2 (3)");
    }

    #[test]
    fn names_stay_in_their_folder() {
        for name in ["", ".", "..", "a/b", "../a"] {
            assert!(check_name("/home/me", name).is_err(), "{name}");
        }
        assert!(check_name("/home/me", "a\\b").is_ok());
        assert!(check_name("C:\\Users", "a\\b").is_err());
    }

    #[test]
    fn errors_are_told_plainly() {
        let machine: Machine = serde_json::from_value(json!({ "authid": "", "name": "office", "realm": "" })).unwrap();
        let told = |message: &str| tidy(anyhow!("{message}"), &machine, "open /root").to_string();
        assert_eq!(told("the machine is offline"), "office is offline");
        assert_eq!(told("failed to join: wamp.error.no_such_realm"), "office is offline");
        assert_eq!(
            told("wamp.error.operation_failed: open /root: permission denied"),
            "You don't have permission to open /root"
        );
        assert_eq!(told("disk full"), "Couldn't open /root: disk full");
    }

    #[test]
    fn blocks_are_asked_for_ahead_until_they_wait() {
        let ms = Duration::from_millis;
        assert_eq!(blocks_ahead(4, ms(150), ms(150)), 6);
        assert_eq!(blocks_ahead(4, ms(500), ms(150)), 3);
        assert_eq!(blocks_ahead(2, ms(5000), ms(150)), 2);
        assert_eq!(blocks_ahead(BLOCKS_AHEAD, ms(1), ms(1)), BLOCKS_AHEAD);
    }

    pub fn this_machine() -> (std::path::PathBuf, Machine) {
        let dir = config_dir().unwrap();
        let machine = machines(&dir).unwrap().remove(0);
        (dir, machine)
    }

    /// A folder of its own, removed after.
    pub struct Folder(pub std::path::PathBuf);

    impl Folder {
        pub fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("deskconn-files-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        pub fn path(&self, name: &str) -> String {
            self.0.join(name).to_str().unwrap().to_owned()
        }

        fn names(&self, name: &str) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(self.0.join(name))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn manages_files_without_replacing_any() {
        let (dir, machine) = this_machine();
        let folder = Folder::new("manage");
        let here = folder.path("");
        let here = here.trim_end_matches('/');

        create_folder(&dir, &machine, here, "one").await.unwrap();
        assert!(create_folder(&dir, &machine, here, "one").await.is_err());
        std::fs::write(folder.path("a.txt"), "a").unwrap();
        std::fs::write(folder.path("b.txt"), "b").unwrap();
        assert!(rename(&dir, &machine, &folder.path("a.txt"), "b.txt").await.is_err());
        assert_eq!(std::fs::read(folder.path("b.txt")).unwrap(), b"b");
        rename(&dir, &machine, &folder.path("a.txt"), "c.txt").await.unwrap();

        std::os::unix::fs::symlink("one", folder.path("link")).unwrap();
        let listing = list(&dir, &machine, here, 0).await.unwrap();
        let entry = |name: &str| listing.entries.iter().find(|entry| entry.name == name).unwrap();
        assert!(entry("one").is_dir && entry("link").is_symlink);
        assert_eq!(
            list(&dir, &machine, &folder.path("link"), 0).await.unwrap().path,
            folder.path("one")
        );
        assert!(list(&dir, &machine, &folder.path("b.txt"), 0).await.is_err());

        put(&dir, &machine, entry("c.txt"), here, false).await.unwrap();
        put(&dir, &machine, entry("c.txt"), &folder.path("one"), false)
            .await
            .unwrap();
        put(&dir, &machine, entry("c.txt"), &folder.path("one"), true)
            .await
            .unwrap();
        assert!(
            put(&dir, &machine, entry("one"), &folder.path("one"), true)
                .await
                .is_err()
        );
        assert_eq!(folder.names("one"), ["c (2).txt", "c.txt"]);
        assert_eq!(folder.names(""), ["b.txt", "c (2).txt", "link", "one"]);

        delete(&dir, &machine, &folder.path("one")).await.unwrap();
        assert_eq!(folder.names(""), ["b.txt", "c (2).txt", "link"]);
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn lists_large_folders_a_page_at_a_time() {
        let (dir, machine) = this_machine();
        let folder = Folder::new("large");
        for n in 0..PAGE + 10 {
            std::fs::write(folder.path(&format!("{n:05}")), "").unwrap();
        }
        let first = list(&dir, &machine, &folder.path(""), 0).await.unwrap();
        assert_eq!(first.entries.len(), PAGE);
        let rest = list_more(&dir, &machine, &first.path, &first.next).await.unwrap();
        assert_eq!((rest.entries.len(), rest.next.as_str()), (10, ""));
        let all = list(&dir, &machine, &folder.path(""), PAGE + 1).await.unwrap();
        assert_eq!(all.entries.len(), PAGE + 10);
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn transfers_files_whole_or_not_at_all() {
        let (dir, machine) = this_machine();
        let folder = Folder::new("transfer");
        std::fs::create_dir(folder.path("to")).unwrap();
        let data: Vec<u8> = (0..CHUNK * 5 + 7).map(|n| (n % 251) as u8).collect();
        let from = folder.0.join("data.bin");
        std::fs::write(&from, &data).unwrap();

        for _ in 0..2 {
            let (done, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
            upload(&dir, &machine, &from, &folder.path("to"), &done, cancelled)
                .await
                .unwrap();
            assert_eq!(done.done.into_inner(), data.len() as u64);
        }
        assert_eq!(folder.names("to"), ["data (2).bin", "data.bin"]);
        assert_eq!(std::fs::read(folder.path("to/data (2).bin")).unwrap(), data);

        let (done, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let back = folder.0.join("back.bin");
        let listing = list(&dir, &machine, &folder.path(""), 0).await.unwrap();
        let entry = |name: &str| listing.entries.iter().find(|entry| entry.name == name).unwrap();
        download(&dir, &machine, entry("data.bin"), &back, &done, cancelled)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&back).unwrap(), data);

        // Cancelled under way, with much more to go, each leaves nothing behind.
        let large = folder.0.join("large.bin");
        std::fs::File::create(&large).unwrap().set_len(8 << 30).unwrap();
        let (done, (cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let stop = async {
            while done.done.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop(cancel);
        };
        let to = folder.path("to");
        let (sent, ()) = tokio::join!(upload(&dir, &machine, &large, &to, &done, cancelled), stop);
        assert!(sent.is_err());
        let (done, (cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let stop = async {
            while done.done.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop(cancel);
        };
        let listing = list(&dir, &machine, &folder.path(""), 0).await.unwrap();
        let mut entries = listing.entries.iter();
        let large = entries.find(|entry| entry.name == "large.bin").unwrap();
        let copy = folder.0.join("to/large.bin");
        let (received, ()) = tokio::join!(download(&dir, &machine, large, &copy, &done, cancelled), stop);
        assert!(received.is_err());
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(folder.names("to"), ["data (2).bin", "data.bin"]);
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn copies_across_whole_or_not_at_all() {
        // From this machine to itself: it goes the same way as to another.
        let (dir, machine) = this_machine();
        let folder = Folder::new("across");
        std::fs::create_dir(folder.path("to")).unwrap();
        let data: Vec<u8> = (0..CHUNK * 5 + 7).map(|n| (n % 251) as u8).collect();
        std::fs::write(folder.path("data.bin"), &data).unwrap();
        std::fs::set_permissions(folder.path("data.bin"), PermissionsExt::from_mode(0o750)).unwrap();
        std::fs::write(folder.path("empty"), "").unwrap();
        std::os::unix::fs::symlink("data.bin", folder.path("link")).unwrap();
        std::os::unix::fs::symlink("to", folder.path("folder")).unwrap();
        std::fs::File::create(folder.path("large.bin"))
            .unwrap()
            .set_len(8 << 30)
            .unwrap();
        let listing = list(&dir, &machine, &folder.path(""), 0).await.unwrap();
        let entry = |name: &str| listing.entries.iter().find(|entry| entry.name == name).unwrap();
        let to = folder.path("to");

        for name in ["data.bin", "data.bin", "empty", "link"] {
            let (done, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
            copy_across(&dir, &machine, entry(name), &machine, &to, &done, cancelled)
                .await
                .unwrap();
        }
        let copied = ["data (2).bin", "data.bin", "empty", "link"];
        assert_eq!(folder.names("to"), copied);
        for name in ["data (2).bin", "data.bin", "link"] {
            assert_eq!(std::fs::read(folder.0.join("to").join(name)).unwrap(), data);
        }
        let metadata = std::fs::metadata(folder.path("to/data.bin")).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o700, 0o700);

        // A file that's gone is refused.
        let gone = Entry {
            path: folder.path("gone"),
            ..entry("empty").clone()
        };
        let (done, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let refused = copy_across(&dir, &machine, &gone, &machine, &to, &done, cancelled).await;
        assert!(refused.unwrap_err().to_string().contains("doesn't exist"));

        // So is a name that leads out of the folder.
        let sneaky = Entry {
            name: "../sneaky".to_owned(),
            ..entry("empty").clone()
        };
        let (done, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let refused = copy_across(&dir, &machine, &sneaky, &machine, &to, &done, cancelled).await;
        assert!(refused.unwrap_err().to_string().contains("isn't a name"));
        assert!(!folder.0.join("sneaky").exists());

        let (done, (cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let stop = async {
            while done.done.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop(cancel);
        };
        let large = entry("large.bin");
        let (sent, ()) = tokio::join!(
            copy_across(&dir, &machine, large, &machine, &to, &done, cancelled),
            stop
        );
        assert!(sent.is_err());
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(folder.names("to"), copied);
        assert!(folder.0.join("large.bin").exists());
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn folders_go_whole_every_way() {
        let (dir, machine) = this_machine();
        let folder = Folder::new("folders");
        // More than are made at a time, with large files between small ones, for each has a stream.
        std::fs::create_dir_all(folder.path("from/deep/er")).unwrap();
        std::fs::create_dir_all(folder.path("from/empty")).unwrap();
        std::fs::create_dir(folder.path("to")).unwrap();
        for n in 0..INIT_AT_ONCE + 5 {
            std::fs::write(folder.path(&format!("from/{n}")), format!("{n}")).unwrap();
        }
        let large: Vec<u8> = (0..CHUNK * 3 + 7).map(|n| (n % 251) as u8).collect();
        for name in ["from/100.bin", "from/deep/large.bin"] {
            std::fs::write(folder.path(name), &large).unwrap();
        }
        std::fs::write(folder.path("from/deep/er/run.sh"), "run").unwrap();
        std::fs::set_permissions(folder.path("from/deep/er/run.sh"), PermissionsExt::from_mode(0o4755)).unwrap();
        std::fs::write(folder.path("from/nothing"), "").unwrap();
        // Links aren't followed: this one leads back.
        std::os::unix::fs::symlink("..", folder.path("from/deep/back")).unwrap();

        let same = |copy: &str| {
            let compared = std::process::Command::new("diff")
                .args(["-r", "--no-dereference", "--exclude=back"])
                .args([folder.path("from"), folder.path(copy)])
                .output()
                .unwrap();
            assert!(
                compared.status.success(),
                "{}",
                String::from_utf8_lossy(&compared.stdout)
            );
            let script = std::fs::metadata(folder.0.join(copy).join("deep/er/run.sh")).unwrap();
            assert_eq!(script.permissions().mode() & 0o700, 0o700);
            assert!(!folder.0.join(copy).join("deep/back").exists());
        };
        let listing = list(&dir, &machine, &folder.path(""), 0).await.unwrap();
        let entry = listing.entries.iter().find(|entry| entry.name == "from").unwrap();
        let (to, local) = (folder.path("to"), folder.0.join("from"));

        let (progress, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
        upload(&dir, &machine, &local, &to, &progress, cancelled).await.unwrap();
        same("to/from");
        assert_eq!(progress.done.into_inner(), progress.total.into_inner());
        assert_eq!(progress.left_out.into_inner(), 1);

        let (progress, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
        copy_across(&dir, &machine, entry, &machine, &to, &progress, cancelled)
            .await
            .unwrap();
        same("to/from (2)");
        assert_eq!(progress.left_out.into_inner(), 1);

        let (progress, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let down = folder.0.join("to/down");
        download(&dir, &machine, entry, &down, &progress, cancelled)
            .await
            .unwrap();
        same("to/down");
        // A folder that's there isn't replaced.
        let (progress, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let again = download(&dir, &machine, entry, &down, &progress, cancelled).await;
        assert!(again.is_err());
        same("to/down");
        assert_eq!(folder.names("to"), ["down", "from", "from (2)"]);

        // Cancelled under way, nothing is left, but the folder it's from.
        std::fs::File::create(folder.path("from/large"))
            .unwrap()
            .set_len(8 << 30)
            .unwrap();
        let (progress, (cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let stop = async {
            while progress.done.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop(cancel);
        };
        let (sent, ()) = tokio::join!(
            copy_across(&dir, &machine, entry, &machine, &to, &progress, cancelled),
            stop
        );
        assert!(sent.is_err());
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(folder.names("to"), ["down", "from", "from (2)"]);
        assert!(folder.0.join("from/nothing").exists());
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn says_what_is_denied() {
        let (dir, machine) = this_machine();
        let folder = Folder::new("denied");
        std::fs::create_dir(folder.path("locked")).unwrap();
        std::fs::set_permissions(folder.path("locked"), PermissionsExt::from_mode(0o000)).unwrap();
        let denied = list(&dir, &machine, &folder.path("locked"), 0).await.unwrap_err();
        assert!(
            denied.to_string().starts_with("You don't have permission to open"),
            "{denied}"
        );
        let missing = list(&dir, &machine, &folder.path("missing"), 0).await.unwrap_err();
        assert!(missing.to_string().ends_with("it doesn't exist"), "{missing}");
    }
}
