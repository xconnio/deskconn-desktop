//! What's dragged out of the window, as files of a filesystem that the app serves, read from their
//! machine only as they're read here. The app they're dropped on finds them at once, and downloads
//! them by copying them, with its own progress, errors and way to cancel.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use deskconn_daemon::{Machine, runtime};
use fuser::{
    BackgroundSession, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo,
    LockOwner, MountOption, OpenFlags, ReplyAttr, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen,
    Request,
};
use tokio::io::AsyncReadExt;
use tokio::sync::{OnceCell, mpsc};

use crate::offer::Copying;
use crate::source::{Entry, FileReader, Tree, is_missing, machine_tree, name_of};

/// How long the kernel may go without asking again what a file is.
const KEPT: Duration = Duration::from_secs(1);
/// How much of a file is read ahead of the app that reads it.
const AHEAD: usize = 4 * 1024 * 1024;
/// How long the machine has to send what an app waits for, which can't give up by itself.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// How long it has to list all that's in a folder.
const TREE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

static MOUNTED: Mutex<Option<Mounted>> = Mutex::new(None);

struct Mounted {
    files: Arc<Files>,
    at: PathBuf,
    /// Unmounts it as it's dropped.
    _session: BackgroundSession,
}

/// The files. An inode is an offer's number, from 1, by one in it: 0 is its folder, the only thing
/// in which is what's offered, and the others are the items of its tree, from 1.
// ponytail: offers are kept until the app quits: apps may have them open, and they're small, but
// for the trees of folders that were read.
#[derive(Default)]
struct Files {
    offers: Mutex<Vec<Arc<Offered>>>,
    open: Mutex<HashMap<u64, Open>>,
    opened: AtomicU64,
}

/// A file that's open: what's read of it is asked for by the first.
type Open = (mpsc::UnboundedSender<Read>, Arc<Offered>);

struct Offered {
    dir: PathBuf,
    key: String,
    machine: Machine,
    entry: Entry,
    at: SystemTime,
    reader: Arc<FileReader>,
    listed: OnceCell<Listed>,
    copying: Arc<Copying>,
}

/// A tree, by which items are in which.
struct Listed {
    tree: Tree,
    /// Each item's number, by its path in the tree.
    numbers: HashMap<String, usize>,
    /// The numbers of the items in each.
    within: Vec<Vec<usize>>,
}

/// What an app asks for of a file: from where, and how much.
struct Read {
    offset: u64,
    length: u32,
    reply: ReplyData,
}

/// The folder of the mounts, by process: other DeskConn windows know offers by it.
pub fn mounts() -> Result<PathBuf> {
    Ok(dirs::runtime_dir().context("no runtime folder")?.join("deskconn-files"))
}

/// The path that entry is served at, and how the copy of it goes, once it's dropped.
pub fn offer(dir: &Path, machine: &Machine, entry: &Entry, key: &str) -> Result<(PathBuf, Arc<Copying>)> {
    let copying = Arc::new(Copying::default());
    let mut mounted = MOUNTED.lock().unwrap();
    if mounted.is_none() {
        *mounted = Some(mount()?);
    }
    let mounted = mounted.as_ref().context("not mounted")?;
    let offered = Arc::new(Offered {
        dir: dir.to_owned(),
        key: key.to_owned(),
        machine: machine.clone(),
        entry: entry.clone(),
        at: SystemTime::now(),
        reader: Arc::new(FileReader::new(dir, machine, String::new())),
        listed: OnceCell::new(),
        copying: copying.clone(),
    });
    mounted.files.offers.lock().unwrap().push(offered.clone());
    if !entry.is_dir {
        // For it to be known by the time it's dropped. If it fails, it's tried again then.
        runtime().spawn(async move { offered.listed().await.map(|_| ()) });
    }
    Ok((mounted.at.join(key).join(&entry.name), copying))
}

pub fn unmount() {
    let mounted = MOUNTED.lock().unwrap().take();
    if let Some(Mounted { at, _session, .. }) = mounted {
        drop(_session);
        let _ = std::fs::remove_dir(at);
    }
}

fn mount() -> Result<Mounted> {
    let mounts = mounts()?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&mounts)?;
    // Those of processes that ended without unmounting them.
    for old in std::fs::read_dir(&mounts)?.flatten() {
        if !Path::new("/proc").join(old.file_name()).exists() {
            let _ = Command::new("fusermount3")
                .arg("-uz")
                .arg(old.path())
                .stderr(Stdio::null())
                .status();
            let _ = std::fs::remove_dir(old.path());
        }
    }
    let at = mounts.join(std::process::id().to_string());
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&at)?;
    let files = Arc::new(Files::default());
    let mut config = Config::default();
    config.mount_options = vec![MountOption::RO, MountOption::FSName("deskconn-files".to_owned())];
    let session = fuser::spawn_mount(Served(files.clone()), &at, &config).inspect_err(|_| {
        let _ = std::fs::remove_dir(&at);
    })?;
    Ok(Mounted {
        files,
        at,
        _session: session,
    })
}

impl Offered {
    async fn listed(&self) -> Result<&Listed> {
        let list = async {
            let limit = if self.entry.is_dir { TREE_TIMEOUT } else { READ_TIMEOUT };
            let tree = machine_tree(&self.dir, &self.machine, &self.entry);
            Ok(Listed::new(tokio::time::timeout(limit, tree).await??))
        };
        self.listed.get_or_try_init(|| list).await
    }

    /// What the item of number is, with its size and mode.
    async fn item(&self, number: usize) -> Result<(FileType, u64, u32)> {
        // Nothing that's in a folder is listed until it's looked into.
        if number == 0 || (number == 1 && self.entry.is_dir) {
            return Ok((FileType::Directory, 0, 0o700));
        }
        let listed = self.listed().await?;
        let item = listed.tree.items.get(number - 1).context("no such file")?;
        Ok(match item.is_dir {
            // One that can't be written in can't be copied: what's in it is written after it.
            true => (FileType::Directory, 0, item.mode | 0o700),
            false => (FileType::RegularFile, item.size, item.mode),
        })
    }

    /// The number of the item called name in the one of number, if there is one.
    async fn child(&self, number: usize, name: &str) -> Result<Option<usize>> {
        if number == 0 {
            return Ok((name == self.entry.name).then_some(1));
        }
        let listed = self.listed().await?;
        let folder = listed.tree.items.get(number - 1).context("no such folder")?;
        Ok(listed.numbers.get(&format!("{}/{name}", folder.rel)).copied())
    }

    /// The numbers, names and types of what's in the item of number.
    async fn children(&self, number: usize) -> Result<Vec<(usize, String, FileType)>> {
        if number == 0 {
            let (kind, ..) = self.item(1).await?;
            return Ok(vec![(1, self.entry.name.clone(), kind)]);
        }
        let listed = self.listed().await?;
        let within = listed.within.get(number - 1).context("no such folder")?;
        let child = |&number: &usize| {
            let item = &listed.tree.items[number - 1];
            let kind = match item.is_dir {
                true => FileType::Directory,
                false => FileType::RegularFile,
            };
            (number, name_of(&item.rel).to_owned(), kind)
        };
        Ok(within.iter().map(child).collect())
    }

    async fn attributes(&self, ino: u64) -> Result<FileAttr> {
        let (kind, size, mode) = self.item(split(ino).1).await?;
        Ok(attributes(ino, kind, size, mode, self.at))
    }
}

impl Listed {
    fn new(tree: Tree) -> Self {
        let paths = tree.items.iter().enumerate();
        let numbers: HashMap<_, _> = paths.map(|(index, item)| (item.rel.clone(), index + 1)).collect();
        let mut within = vec![Vec::new(); tree.items.len()];
        for (index, item) in tree.items.iter().enumerate().skip(1) {
            let above = item.rel.rsplit_once('/').and_then(|(above, _)| numbers.get(above));
            if let Some(above) = above {
                within[above - 1].push(index + 1);
            }
        }
        Self { tree, numbers, within }
    }
}

/// An inode's offer, from 1, and its number in that.
fn split(ino: u64) -> (usize, usize) {
    ((ino >> 32) as usize, (ino & u64::from(u32::MAX)) as usize)
}

fn inode(offer: usize, number: usize) -> u64 {
    (offer as u64) << 32 | number as u64
}

fn attributes(ino: u64, kind: FileType, size: u64, mode: u32, at: SystemTime) -> FileAttr {
    static OWNER: OnceLock<(u32, u32)> = OnceLock::new();
    let (uid, gid) = *OWNER.get_or_init(|| {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata("/proc/self").map_or((0, 0), |own| (own.uid(), own.gid()))
    });
    FileAttr {
        ino: INodeNo(ino),
        size,
        blocks: size.div_ceil(512),
        atime: at,
        mtime: at,
        ctime: at,
        crtime: at,
        kind,
        perm: mode as u16,
        nlink: 1,
        uid,
        gid,
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}

fn errno(err: &anyhow::Error) -> Errno {
    let why = err.to_string();
    if is_missing(&why) {
        Errno::ENOENT
    } else if why.contains("permission denied") {
        Errno::EACCES
    } else {
        Errno::EIO
    }
}

/// Answers what an app reads of the item of number, a file at path, until it closes it. It's mostly read from one end
/// to the other, so what comes next is on its way already.
async fn answer(
    offered: Arc<Offered>,
    number: usize,
    path: String,
    size: u64,
    mut asked: mpsc::UnboundedReceiver<Read>,
) {
    let copying = &offered.copying;
    let mut coming = None;
    let mut at = 0;
    while let Some(Read { offset, length, reply }) = asked.recv().await {
        if copying.is_cancelled() {
            reply.error(Errno::ECANCELED);
            continue;
        }
        let end = size.min(offset + u64::from(length));
        let mut block = vec![0; end.saturating_sub(offset) as usize];
        if block.is_empty() {
            reply.data(&[]);
            continue;
        }
        let mut input = match coming.take() {
            Some(input) if at == offset => input,
            _ => {
                let (mut out, input) = tokio::io::duplex(AHEAD);
                let (reader, path) = (offered.reader.clone(), path.clone());
                // It stops as its other end is dropped, or fails that.
                tokio::spawn(async move { reader.read_path(&path, offset..size, &mut out).await });
                input
            }
        };
        match tokio::time::timeout(READ_TIMEOUT, input.read_exact(&mut block)).await {
            Ok(Ok(_)) => {
                copying.read(number, block.len() as u64, size);
                reply.data(&block);
                at = end;
                coming = Some(input);
            }
            _ => {
                copying.failed();
                reply.error(Errno::EIO);
            }
        }
    }
}

struct Served(Arc<Files>);

impl Served {
    fn offered(&self, offer: usize) -> Option<Arc<Offered>> {
        self.0.offers.lock().unwrap().get(offer.checked_sub(1)?).cloned()
    }
}

/// Nothing here waits for a machine, which would hold up what's asked of the others.
impl Filesystem for Served {
    fn lookup(&self, _: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let Some(name) = name.to_str().map(str::to_owned) else {
            return reply.error(Errno::ENOENT);
        };
        if parent == INodeNo::ROOT {
            // The last of those with the key is as the entry is now.
            let offers = self.0.offers.lock().unwrap();
            return match offers.iter().rposition(|offered| offered.key == name) {
                Some(index) => {
                    let ino = inode(index + 1, 0);
                    let attributes = attributes(ino, FileType::Directory, 0, 0o700, offers[index].at);
                    reply.entry(&KEPT, &attributes, Generation(0));
                }
                None => reply.error(Errno::ENOENT),
            };
        }
        let (offer, number) = split(parent.0);
        let Some(offered) = self.offered(offer) else {
            return reply.error(Errno::ENOENT);
        };
        runtime().spawn(async move {
            let found = async {
                Ok(match offered.child(number, &name).await? {
                    Some(child) => Some(offered.attributes(inode(offer, child)).await?),
                    None => None,
                })
            };
            match found.await {
                Ok(Some(attributes)) => reply.entry(&KEPT, &attributes, Generation(0)),
                Ok(None) => reply.error(Errno::ENOENT),
                Err(err) => reply.error(errno(&err)),
            }
        });
    }

    fn getattr(&self, _: &Request, ino: INodeNo, _: Option<FileHandle>, reply: ReplyAttr) {
        if ino == INodeNo::ROOT {
            return reply.attr(&KEPT, &attributes(ino.0, FileType::Directory, 0, 0o700, UNIX_EPOCH));
        }
        let Some(offered) = self.offered(split(ino.0).0) else {
            return reply.error(Errno::ENOENT);
        };
        runtime().spawn(async move {
            match offered.attributes(ino.0).await {
                Ok(attributes) => reply.attr(&KEPT, &attributes),
                Err(err) => reply.error(errno(&err)),
            }
        });
    }

    fn readdir(&self, _: &Request, ino: INodeNo, _: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        let (offer, number) = split(ino.0);
        let Some(offered) = self.offered(offer) else {
            // The mount's own folder doesn't tell what's in it.
            return reply.ok();
        };
        runtime().spawn(async move {
            let children = match offered.children(number).await {
                Ok(children) => children,
                Err(err) => return reply.error(errno(&err)),
            };
            let own = [".", ".."].map(|name| (number, name.to_owned(), FileType::Directory));
            let entries = own.into_iter().chain(children).enumerate();
            for (index, (number, name, kind)) in entries.skip(offset as usize) {
                if reply.add(INodeNo(inode(offer, number)), index as u64 + 1, kind, name) {
                    break;
                }
            }
            reply.ok();
        });
    }

    fn open(&self, _: &Request, ino: INodeNo, _: OpenFlags, _: bool, reply: ReplyOpen) {
        let (offer, number) = split(ino.0);
        let Some(offered) = self.offered(offer) else {
            return reply.error(Errno::ENOENT);
        };
        let files = self.0.clone();
        runtime().spawn(async move {
            let listed = match offered.listed().await {
                Ok(listed) => listed,
                Err(err) => return reply.error(errno(&err)),
            };
            let Some(item) = number.checked_sub(1).and_then(|index| listed.tree.items.get(index)) else {
                return reply.error(Errno::ENOENT);
            };
            if offered.copying.is_cancelled() {
                return reply.error(Errno::ECANCELED);
            }
            offered.copying.open(number, item.size, &listed.tree);
            let (ask, asked) = mpsc::unbounded_channel();
            let handle = files.opened.fetch_add(1, Ordering::Relaxed);
            files.open.lock().unwrap().insert(handle, (ask, offered.clone()));
            let path = item.path.to_string_lossy().into_owned();
            tokio::spawn(answer(offered.clone(), number, path, item.size, asked));
            reply.opened(FileHandle(handle), FopenFlags::empty());
        });
    }

    fn read(
        &self,
        _: &Request,
        _: INodeNo,
        handle: FileHandle,
        offset: u64,
        length: u32,
        _: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let open = self.0.open.lock().unwrap();
        // Unanswered, a reply says that it failed.
        if let Some((ask, _)) = open.get(&handle.0) {
            let _ = ask.send(Read { offset, length, reply });
        }
    }

    fn release(
        &self,
        _: &Request,
        _: INodeNo,
        handle: FileHandle,
        _: OpenFlags,
        _: Option<LockOwner>,
        _: bool,
        reply: ReplyEmpty,
    ) {
        let closed = self.0.open.lock().unwrap().remove(&handle.0);
        if let Some((_, offered)) = closed {
            offered.copying.close();
        }
        reply.ok();
    }
}
