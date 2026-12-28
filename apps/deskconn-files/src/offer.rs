//! What's dragged out of the window, for the app it's dropped on to take as a file: another DeskConn
//! window copies it from its machine itself, and other apps read it as it's served, or fetched.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use deskconn_daemon::Machine;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, oneshot};

#[cfg(target_os = "linux")]
use crate::mount;
use crate::source::{Entry, Progress, Tree, check_name, download};

/// How long what was dragged out of the window is kept.
const KEPT: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a folder or a link that was dragged out is taken not to have changed: enough to drag it
/// again once it's fetched.
const FRESH: Duration = Duration::from_secs(10 * 60);
/// How often it's checked that what was dragged out is still to be fetched, or still being copied.
const CHECK: Duration = Duration::from_millis(200);
/// How long an app that copies a folder may take from one file to the next, before it's taken to have
/// stopped; and to open a file again, that it has read only some of.
const COPY_IDLE: Duration = Duration::from_secs(10);
const COPY_REOPEN: Duration = Duration::from_secs(1);

/// What a drag out of the window says it's of, for another DeskConn window to copy it from its
/// machine itself.
#[derive(Serialize, Deserialize)]
struct Offer {
    realm: String,
    entry: Entry,
}

/// Where a file that's dragged out of the window comes from.
pub enum Offering {
    /// It's read from its machine by the app it's dropped on, as that copies it.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Served(Arc<Copying>),
    /// It's to be fetched first.
    ToFetch,
    Fetched,
}

/// How the copy goes that another app makes of what was dropped on it, going by what it reads.
#[derive(Default)]
pub struct Copying {
    pub progress: Arc<Progress>,
    started: Notify,
    cancelled: AtomicBool,
    state: Mutex<CopyState>,
}

#[derive(Default)]
struct CopyState {
    /// How much was read of each file that was opened, by its number.
    read: HashMap<usize, u64>,
    /// How many files there are, and how many of them were read to their end.
    files: usize,
    whole: usize,
    /// How many are open.
    open: usize,
    closed: Option<Instant>,
    failed: bool,
}

/// Why a copy that another app was making isn't whole: that app stopped it.
#[derive(Debug)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the app it was dropped on stopped copying it")
    }
}

impl std::error::Error for Stopped {}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Copying {
    /// Waits for it to be dropped, and read.
    pub async fn started(&self) {
        self.started.notified().await;
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn open(&self, number: usize, size: u64, tree: &Tree) {
        let mut state = self.state.lock().unwrap();
        if state.read.is_empty() {
            state.files = tree.files().count();
            tree.tell(&self.progress);
            self.started.notify_one();
        }
        let opened = state.read.len();
        state.read.entry(number).or_default();
        // There's nothing to read of an empty one.
        state.whole += usize::from(size == 0 && state.read.len() > opened);
        state.open += 1;
    }

    pub fn read(&self, number: usize, length: u64, size: u64) {
        let mut state = self.state.lock().unwrap();
        let read = state.read.entry(number).or_default();
        let more = length.min(size - *read);
        *read += more;
        let is_whole = more > 0 && *read == size;
        self.progress.done.fetch_add(more, Ordering::Relaxed);
        state.whole += usize::from(is_whole);
    }

    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.open -= 1;
        state.closed = Some(Instant::now());
    }

    pub fn failed(&self) {
        self.state.lock().unwrap().failed = true;
    }

    /// Waits until it's over, or cancelled.
    // ponytail: the app doesn't say that it's done, or stopped: it's told by what it reads, so one
    // that waits long between files, as while it asks what to replace, seems to have stopped.
    pub async fn follow(&self, mut cancelled: oneshot::Receiver<()>) -> Result<()> {
        loop {
            {
                let state = self.state.lock().unwrap();
                if state.open == 0 {
                    if state.whole == state.files {
                        return Ok(());
                    }
                    if state.failed {
                        bail!("The machine stopped sending it");
                    }
                    let is_between = state.read.len() == state.whole;
                    let idle = if is_between { COPY_IDLE } else { COPY_REOPEN };
                    if state.closed.is_some_and(|at| at.elapsed() > idle) {
                        return Err(Stopped.into());
                    }
                }
            }
            tokio::select! {
                _ = &mut cancelled => {
                    self.cancelled.store(true, Ordering::Relaxed);
                    bail!("cancelled");
                }
                () = tokio::time::sleep(CHECK) => {}
            }
        }
    }
}

/// The folder of what's dragged out of the window: `<key>.json`, an offer, by `<key>/<name>`, the
/// file, once it's fetched, where it can't be served as it's read.
fn offers() -> Result<PathBuf> {
    let cache = dirs::cache_dir().context("no cache folder")?;
    Ok(cache.join("deskconn-files").join("dragged"))
}

/// Where the file of entry goes for other apps to take it: the same place until it changes.
fn offer_path(machine: &Machine, entry: &Entry) -> Result<PathBuf> {
    // It's a path here, and the name is another machine's word.
    check_name("/", &entry.name)?;
    let mut key = DefaultHasher::new();
    (&machine.realm, &entry.path, entry.size, &entry.mod_time).hash(&mut key);
    Ok(offers()?.join(format!("{:016x}", key.finish())).join(&entry.name))
}

/// The offer of the file at path, if it's where one would be.
fn offer_of(path: &Path) -> Option<PathBuf> {
    let folder = path.parent()?;
    let (above, offers) = (folder.parent()?, offers().ok()?);
    #[cfg(target_os = "linux")]
    let is_served = above
        .parent()
        .is_some_and(|mounts| mount::mounts().is_ok_and(|ours| ours == mounts));
    #[cfg(not(target_os = "linux"))]
    let is_served = false;
    if above != offers && !is_served {
        return None;
    }
    Some(offers.join(folder.file_name()?).with_extension("json"))
}

/// Offers entry to whatever it's dropped on outside the window, as a file at the path returned, and
/// says where it comes from. Where it can't be served, there's no file until it's fetched, rather
/// than a part of it.
pub fn offer(dir: &Path, machine: &Machine, entry: &Entry) -> Result<(PathBuf, Offering)> {
    let path = offer_path(machine, entry)?;
    let folder = path.parent().context("no folder")?;
    let offers = folder.parent().context("no folder")?;
    // They're the user's files: nobody else's to read.
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(offers)?;
    for old in std::fs::read_dir(offers)?.flatten() {
        let age = old.metadata().and_then(|metadata| metadata.modified());
        let is_old = age.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > KEPT));
        if is_old && old.path() != folder {
            let _ = std::fs::remove_dir_all(old.path()).or_else(|_| std::fs::remove_file(old.path()));
        }
    }
    let offer = Offer {
        realm: machine.realm.clone(),
        entry: entry.clone(),
    };
    std::fs::write(folder.with_extension("json"), serde_json::to_vec(&offer)?)?;
    #[cfg(target_os = "linux")]
    if let Some(key) = folder.file_name().and_then(|key| key.to_str())
        && let Ok((served, copying)) = mount::offer(dir, machine, entry, key)
    {
        return Ok((served, Offering::Served(copying)));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = dir;
    // What's in a folder, or what a link leads to, may have changed without either saying so.
    let fetched = folder.metadata().and_then(|metadata| metadata.modified());
    let is_old = fetched.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > FRESH));
    if (entry.is_symlink || entry.is_dir) && is_old {
        let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir_all(&path));
    }
    let offering = if path.exists() {
        Offering::Fetched
    } else {
        Offering::ToFetch
    };
    Ok((path, offering))
}

/// Stops serving what was offered.
pub fn stop() {
    #[cfg(target_os = "linux")]
    mount::unmount();
}

/// Takes back what was offered of entry, if it was: it was dropped in the window after all.
pub fn withdraw(machine: &Machine, entry: &Entry) {
    if let Some(offer) = offer_path(machine, entry).ok().and_then(|path| offer_of(&path)) {
        let _ = std::fs::remove_file(offer);
    }
}

/// What a file dropped from outside the window is, if another DeskConn window offered it. Taking
/// it stops that one from fetching it.
pub fn take(dir: &Path, path: &Path) -> Option<(Machine, Entry)> {
    let file = offer_of(path)?;
    let offer: Offer = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
    let mut machines = deskconn_daemon::machines(dir).ok()?.into_iter();
    let machine = machines.find(|machine| machine.realm == offer.realm)?;
    let _ = std::fs::remove_file(file);
    Some((machine, offer.entry))
}

/// Downloads entry to the path it's offered at, unless the offer is taken first.
pub async fn fetch(
    dir: &Path,
    machine: &Machine,
    entry: &Entry,
    path: &Path,
    progress: &Progress,
    cancelled: oneshot::Receiver<()>,
) -> Result<()> {
    let offer = offer_of(path).context("not an offer")?;
    let folder = path.parent().context("no folder")?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    let (stop, stopped) = oneshot::channel();
    let fetched = download(dir, machine, entry, path, progress, stopped);
    let taken = async {
        while offer.exists() {
            tokio::time::sleep(CHECK).await;
        }
    };
    tokio::pin!(fetched);
    tokio::select! {
        biased;
        _ = cancelled => {
            drop(stop);
            fetched.await
        }
        () = taken => {
            drop(stop);
            let _ = fetched.await;
            Ok(())
        }
        result = &mut fetched => result,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{FileExt, PermissionsExt};

    use super::*;
    use crate::source::list;
    use crate::source::tests::{Folder, this_machine};

    /// The tests share what offers are served by.
    static OFFERING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn offers_are_fetched_until_taken() {
        let _alone = OFFERING.lock().await;
        let (dir, machine) = this_machine();
        let folder = Folder::new("offer");
        std::fs::write(folder.path("a.txt"), "a").unwrap();
        std::fs::File::create(folder.path("large.bin"))
            .unwrap()
            .set_len(8 << 30)
            .unwrap();
        let listing = list(&dir, &machine, &folder.path(""), 0).await.unwrap();
        let entry = |name: &str| listing.entries.iter().find(|entry| entry.name == name).unwrap();

        offer(&dir, &machine, entry("a.txt")).unwrap();
        let path = offer_path(&machine, entry("a.txt")).unwrap();
        let (done, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
        fetch(&dir, &machine, entry("a.txt"), &path, &done, cancelled)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"a");
        let (from, taken) = take(&dir, &path).unwrap();
        assert_eq!((from.realm, taken.path), (machine.realm.clone(), folder.path("a.txt")));
        assert!(take(&dir, &path).is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();

        // Taken by another window, the rest of it isn't fetched, and nothing is left.
        offer(&dir, &machine, entry("large.bin")).unwrap();
        let path = offer_path(&machine, entry("large.bin")).unwrap();
        let (done, (_cancel, cancelled)) = (Progress::default(), oneshot::channel());
        let taken = async {
            while done.done.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            take(&dir, &path).unwrap();
        };
        let large = entry("large.bin");
        let (fetched, ()) = tokio::join!(fetch(&dir, &machine, large, &path, &done, cancelled), taken);
        fetched.unwrap();
        assert!(done.done.into_inner() < large.size);
        std::fs::remove_dir(path.parent().unwrap()).unwrap();

        // Only what was offered is taken for it.
        assert!(take(&dir, &folder.0.join("a.txt")).is_none());
        let sneaky = Entry {
            name: "../a".to_owned(),
            ..large.clone()
        };
        assert!(offer(&dir, &machine, &sneaky).is_err());
    }

    /// Reads what's served as another app would.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a running daemon, and FUSE"]
    async fn offers_are_served_as_they_are_read() {
        let _alone = OFFERING.lock().await;
        let (dir, machine) = this_machine();
        let folder = Folder::new("served");
        std::fs::create_dir_all(folder.path("all/sub/empty")).unwrap();
        // No block of it is like another.
        let bytes: Vec<u8> = (0..5_000_000_u32).flat_map(u32::to_le_bytes).collect();
        std::fs::write(folder.path("all/sub/data.bin"), &bytes).unwrap();
        std::fs::write(folder.path("data.bin"), &bytes).unwrap();
        std::fs::write(folder.path("all/none"), "").unwrap();
        std::fs::write(folder.path("all/run.sh"), "run").unwrap();
        std::fs::set_permissions(folder.path("all/run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(folder.path("all/run.sh"), folder.path("link")).unwrap();
        let listing = list(&dir, &machine, &folder.path(""), 0).await.unwrap();
        let entry = |name: &str| listing.entries.iter().find(|entry| entry.name == name).unwrap();
        let run = |program: &str, args: &[&Path]| {
            let status = std::process::Command::new(program).args(args).status().unwrap();
            assert!(status.success(), "{program}");
        };

        let offer = |name: &str| match offer(&dir, &machine, entry(name)).unwrap() {
            (path, Offering::Served(copying)) => (path, copying),
            _ => panic!("it isn't served"),
        };
        let (served, copying) = offer("all");
        let copy = folder.0.join("copy");
        run("cp", &[Path::new("-r"), &served, &copy]);
        run("diff", &[Path::new("-r"), &folder.0.join("all"), &copy]);
        let mode = std::fs::metadata(copy.join("run.sh")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);

        // It's told how that went, once it began.
        let (_cancel, cancelled) = oneshot::channel();
        copying.started().await;
        copying.follow(cancelled).await.unwrap();
        let progress = &copying.progress;
        assert_eq!(progress.done.load(Ordering::Relaxed), bytes.len() as u64 + 3);
        assert_eq!(progress.total.load(Ordering::Relaxed), bytes.len() as u64 + 3);

        // One that the app stops isn't done, and one that's cancelled can't be read on.
        let (data, copying) = offer("data.bin");
        let start = |file: &std::fs::File| file.read_exact_at(&mut [0; 1000], 0);
        let file = std::fs::File::open(&data).unwrap();
        start(&file).unwrap();
        drop(file);
        let (_cancel, cancelled) = oneshot::channel();
        let stopped = copying.follow(cancelled).await.unwrap_err();
        assert!(stopped.is::<Stopped>());
        let (data, copying) = offer("data.bin");
        let file = std::fs::File::open(&data).unwrap();
        start(&file).unwrap();
        let (cancel, cancelled) = oneshot::channel();
        drop(cancel);
        assert!(copying.follow(cancelled).await.is_err());
        assert!(file.read_exact_at(&mut [0; 1000], 15_000_000).is_err());
        assert!(std::fs::File::open(&data).is_err());
        drop(file);

        // By parts, in any order, and after one that's read no further.
        let file = std::fs::File::open(served.join("sub/data.bin")).unwrap();
        for at in [19_000_000, 7, 12_345_678] {
            let mut part = [0; 1000];
            file.read_exact_at(&mut part, at as u64).unwrap();
            assert_eq!(part[..], bytes[at..at + 1000]);
        }
        drop(file);

        // What was dragged can't be changed, or removed, as by an app that moves it.
        assert!(std::fs::remove_file(served.join("run.sh")).is_err());
        assert!(std::fs::write(served.join("run.sh"), "").is_err());

        let (link, _) = offer("link");
        assert_eq!(std::fs::read(&link).unwrap(), b"run");
        let (_, taken) = take(&dir, &link).unwrap();
        assert_eq!(taken.path, folder.path("link"));
        take(&dir, &served).unwrap();

        stop();
        assert!(!served.exists());
        assert!(!mount::mounts().unwrap().join(std::process::id().to_string()).exists());
    }
}
