//! A machine's files, through the daemon's file procedures: on this machine as on the others.
//!
//! The daemon's own rename, copy and upload replace what has the name they're given, without
//! asking. Nothing here does: a name that's taken is refused, or another one is found.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::ops::Range;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use deskconn_daemon::{BoxStream, Daemon, Machine};
use deskconn_terminal::{Keys, exchange_keys, read_frame, write_frame};
use serde::{Deserialize, Deserializer};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;

/// How many of a folder's entries are listed at a time: a listing is one message, of 1 MiB at
/// most.
const PAGE: usize = 500;
/// How long a machine has to list a folder.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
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
const CHUNK: usize = 512 * 1024;

const FILE_BROWSE: &str = "com.deskconn.file.browse";
const FILE_RENAME: &str = "com.deskconn.file.rename";
const FILE_COPY: &str = "com.deskconn.file.copy";
const FILE_DELETE: &str = "com.deskconn.file.delete";
const FILE_THUMBNAILS: &str = "com.deskconn.file.thumbnails";
const FILE_READ: &str = "com.deskconn.file.stream.read";
const FILE_INIT: &str = "com.deskconn.file.stream.init";
const FILE_WRITE: &str = "com.deskconn.file.stream.write";

/// What's in a folder, as the machine lists it.
#[derive(Clone, Debug, Deserialize)]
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
}

/// A folder's entries, folders first, by name: the first of them, and where the rest go on from.
#[derive(Debug, Deserialize)]
pub struct Listing {
    /// The folder's path, rooted.
    pub path: String,
    #[serde(default, rename = "parent_path")]
    pub parent: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub entries: Vec<Entry>,
    #[serde(default, rename = "next_cursor")]
    pub next: String,
    #[serde(default)]
    is_dir: bool,
    #[serde(default)]
    link_target: String,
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
        let mut path = remote_path(path);
        for _ in 0..LINKS {
            let mut listing = browse(&daemon, machine, &path, "", PAGE).await?;
            if !listing.link_target.is_empty() {
                path = link_path(&listing.path, &listing.link_target);
                continue;
            }
            if !listing.is_dir {
                bail!("{} is a file, not a folder", listing.path);
            }
            while listing.entries.len() < at_least && !listing.next.is_empty() {
                let more = browse(&daemon, machine, &path, &listing.next, PAGE).await?;
                listing.entries.extend(more.entries);
                listing.next = more.next;
            }
            return Ok(listing);
        }
        bail!("too many links")
    };
    in_time(listed).await.map_err(|err| tidy(err, machine, &doing))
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
        init(&daemon, machine, parent, name, 0, 0o755, true).await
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

/// Uploads the file at local into folder, by another name if its own is taken, adding to done the
/// bytes sent, until it's cancelled, as by dropping the sender.
///
/// It goes by a name of its own until it's whole: the machine makes room for all of it first, so
/// one cut short would look whole.
pub async fn upload(
    dir: &Path,
    machine: &Machine,
    local: &Path,
    folder: &str,
    done: &AtomicU64,
    cancelled: oneshot::Receiver<()>,
) -> Result<()> {
    let name = local.file_name().context("not a file")?.to_string_lossy();
    let temporary = temporary_name();
    let sent = async {
        let daemon = Daemon::connect(dir).await?;
        send(&daemon, machine, local, folder, &temporary, done).await?;
        let to = free_path(&daemon, machine, folder, &name, false).await?;
        rename_to(&daemon, machine, &join(folder, &temporary), &to).await
    };
    let sent = tokio::select! {
        // First, for one cancelled as it waited to start not to.
        biased;
        _ = cancelled => Err(anyhow!("cancelled")),
        sent = sent => sent,
    };
    if sent.is_err() {
        // On another connection: the upload's went with it, which is what stops it.
        if let Ok(daemon) = Daemon::connect(dir).await {
            let _ = remove(&daemon, machine, &join(folder, &temporary)).await;
        }
    }
    sent.map_err(|err| tidy(err, machine, &format!("upload to {folder}")))
}

/// Sends the file at local to folder, as name.
async fn send(
    daemon: &Daemon,
    machine: &Machine,
    local: &Path,
    folder: &str,
    name: &str,
    done: &AtomicU64,
) -> Result<()> {
    let mut file = std::fs::File::open(local).with_context(|| format!("read {}", local.display()))?;
    let metadata = file.metadata()?;
    let size = metadata.len();
    // Its owner's to write, as the machine opens it again to write it.
    let mode = metadata.permissions().mode() & 0o777 | 0o200;
    init(daemon, machine, folder, name, size, mode, false).await?;
    if size == 0 {
        return Ok(());
    }
    daemon
        .with_stream(&machine.realm, FILE_WRITE, |mut stream| async move {
            let request = json!({
                "op": "write", "path": folder, "rel_path": name, "length": size, "target_is_dir_hint": true,
            });
            let keys = exchange_keys(&mut stream).await?;
            write_frame(&mut stream, &keys.encrypt(&serde_json::to_vec(&request)?)?).await?;
            read_reply(&mut stream, &keys).await?;
            let mut left = size;
            let mut chunk = vec![0; CHUNK];
            while left > 0 {
                let length = left.min(CHUNK as u64) as usize;
                std::io::Read::read_exact(&mut file, &mut chunk[..length])
                    .with_context(|| format!("read {}", local.display()))?;
                write_frame(&mut stream, &keys.encrypt(&chunk[..length])?).await?;
                left -= length as u64;
                done.fetch_add(length as u64, Ordering::Relaxed);
            }
            // Once it's all written there.
            read_reply(&mut stream, &keys).await
        })
        .await
}

/// Makes a folder of name in folder, or a file of size to be written.
async fn init(
    daemon: &Daemon,
    machine: &Machine,
    folder: &str,
    name: &str,
    size: u64,
    mode: u32,
    is_dir: bool,
) -> Result<()> {
    let request = json!({
        "op": "init",
        "path": folder,
        "entries": [{ "rel_path": name, "size": size, "mode": mode, "is_dir": is_dir }],
        "target_is_dir_hint": true,
    });
    let request = serde_json::to_vec(&request)?;
    daemon
        .with_stream(&machine.realm, FILE_INIT, |mut stream| async move {
            let keys = exchange_keys(&mut stream).await?;
            write_frame(&mut stream, &keys.encrypt(&request)?).await?;
            read_reply(&mut stream, &keys).await
        })
        .await
}

async fn read_reply<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, keys: &Keys) -> Result<()> {
    let reply: StreamReply = serde_json::from_slice(&keys.decrypt(&read_frame(stream).await?)?)?;
    if !reply.ok {
        bail!("{}", reply.error);
    }
    Ok(())
}

/// Downloads the file at path to local, replacing what's there once it's whole, adding to done the
/// bytes written, until it's cancelled, as by dropping the sender.
pub async fn download(
    dir: &Path,
    machine: &Machine,
    path: &str,
    local: &Path,
    done: &AtomicU64,
    cancelled: oneshot::Receiver<()>,
) -> Result<()> {
    let temporary = local.with_file_name(temporary_name());
    let received = async {
        let daemon = Daemon::connect(dir).await?;
        let writing = || format!("write {}", local.display());
        let mut file = std::fs::File::create_new(&temporary).with_context(writing)?;
        daemon
            .read_file_chunks(&machine.realm, path, |chunk| {
                file.write_all(&chunk).with_context(writing)?;
                done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                Ok(())
            })
            .await?;
        std::fs::rename(&temporary, local).with_context(writing)
    };
    let received = tokio::select! {
        biased;
        _ = cancelled => Err(anyhow!("cancelled")),
        received = received => received,
    };
    if received.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    received.map_err(|err| tidy(err, machine, &format!("download {}", name_of(path))))
}

/// Reads an image, whole.
pub async fn read_image(dir: &Path, machine: &Machine, entry: &Entry) -> Result<Vec<u8>> {
    let read = async {
        let mut data = Vec::new();
        Daemon::connect(dir)
            .await?
            .read_file_chunks(&machine.realm, &entry.path, |chunk| {
                data.extend(chunk);
                // It may have grown since it was listed.
                if data.len() as u64 > MAX_IMAGE {
                    bail!("it's too large");
                }
                Ok(())
            })
            .await?;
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
    /// A reader of the file of entry, once its first byte is read, to know that it can be.
    pub async fn open(dir: &Path, machine: &Machine, entry: &Entry) -> Result<Arc<Self>> {
        let reader = Arc::new(Self {
            dir: dir.to_owned(),
            machine: machine.clone(),
            path: entry.path.clone(),
            idle: Mutex::default(),
        });
        reader
            .read(0..entry.size.min(1), &mut tokio::io::sink())
            .await
            .map_err(|err| tidy(err, machine, &format!("open {}", entry.name)))?;
        Ok(reader)
    }

    /// Writes a range of the file's bytes to out, as they come.
    pub async fn read(self: &Arc<Self>, mut range: Range<u64>, out: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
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
        while !range.is_empty() {
            match stream.next(&self.path, &range).await {
                Ok(block) => {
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
                    range.start += block.len() as u64;
                    may_fail = true;
                }
                // The machine closes a stream that's left alone, as while a video is paused.
                Err(_) if may_fail => {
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

/// A stream that a machine sends blocks of a file on, in the order they're asked for.
struct ReadStream {
    stream: BoxStream,
    keys: Keys,
    /// The connection the stream is on.
    _daemon: Daemon,
    /// The blocks asked for that are still to come: how long each is, and when it was asked for.
    asked: VecDeque<(u64, Instant)>,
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

    /// The next block of range, whose first ones may have been asked for already.
    async fn next(&mut self, path: &str, range: &Range<u64>) -> Result<Vec<u8>> {
        let mut offset = range.start + self.asked.iter().map(|(length, _)| length).sum::<u64>();
        while self.asked.len() < self.ahead && offset < range.end {
            let length = BLOCK.min(range.end - offset);
            let request = json!({ "op": "read", "path": path, "offset": offset, "length": length });
            let request = self.keys.encrypt(&serde_json::to_vec(&request)?)?;
            write_frame(&mut self.stream, &request).await?;
            self.asked.push_back((length, Instant::now()));
            offset += length;
        }
        self.receive().await
    }

    async fn receive(&mut self) -> Result<Vec<u8>> {
        let (length, asked) = *self.asked.front().context("no block was asked for")?;
        read_reply(&mut self.stream, &self.keys).await?;
        let mut block = Vec::new();
        while (block.len() as u64) < length {
            block.extend(self.keys.decrypt(&read_frame(&mut self.stream).await?)?);
        }
        self.asked.pop_front();
        let took = asked.elapsed();
        self.quickest = self.quickest.min(took);
        if asked >= self.changed {
            self.ahead = blocks_ahead(self.ahead, took, self.quickest);
            self.changed = Instant::now();
        }
        Ok(block)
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

async fn call(daemon: &Daemon, machine: &Machine, procedure: &str, request: serde_json::Value) -> Result<Vec<u8>> {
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
fn check_name(sibling: &str, name: &str) -> Result<()> {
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

fn join(folder: &str, name: &str) -> String {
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

fn is_missing(message: &str) -> bool {
    // As Unix says it, and Windows.
    message.contains("no such file or directory") || message.contains("cannot find the")
}

/// Says what kept from doing something on machine, in plain words where it's known.
fn tidy(err: anyhow::Error, machine: &Machine, doing: &str) -> anyhow::Error {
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
mod tests {
    use super::*;
    use deskconn_daemon::{config_dir, machines};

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

    fn this_machine() -> (std::path::PathBuf, Machine) {
        let dir = config_dir().unwrap();
        let machine = machines(&dir).unwrap().remove(0);
        (dir, machine)
    }

    /// A folder of its own, removed after.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("deskconn-files-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        fn path(&self, name: &str) -> String {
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
            let (done, (_cancel, cancelled)) = (AtomicU64::new(0), oneshot::channel());
            upload(&dir, &machine, &from, &folder.path("to"), &done, cancelled)
                .await
                .unwrap();
            assert_eq!(done.into_inner(), data.len() as u64);
        }
        assert_eq!(folder.names("to"), ["data (2).bin", "data.bin"]);
        assert_eq!(std::fs::read(folder.path("to/data (2).bin")).unwrap(), data);

        let (done, (_cancel, cancelled)) = (AtomicU64::new(0), oneshot::channel());
        let back = folder.0.join("back.bin");
        download(&dir, &machine, &folder.path("data.bin"), &back, &done, cancelled)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&back).unwrap(), data);

        // Cancelled under way, with much more to go, each leaves nothing behind.
        let large = folder.0.join("large.bin");
        std::fs::File::create(&large).unwrap().set_len(8 << 30).unwrap();
        let (done, (cancel, cancelled)) = (AtomicU64::new(0), oneshot::channel());
        let stop = async {
            while done.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop(cancel);
        };
        let to = folder.path("to");
        let (sent, ()) = tokio::join!(upload(&dir, &machine, &large, &to, &done, cancelled), stop);
        assert!(sent.is_err());
        let (done, (cancel, cancelled)) = (AtomicU64::new(0), oneshot::channel());
        let stop = async {
            while done.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop(cancel);
        };
        let (path, copy) = (folder.path("large.bin"), folder.0.join("to/large.bin"));
        let (received, ()) = tokio::join!(download(&dir, &machine, &path, &copy, &done, cancelled), stop);
        assert!(received.is_err());
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(folder.names("to"), ["data (2).bin", "data.bin"]);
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
