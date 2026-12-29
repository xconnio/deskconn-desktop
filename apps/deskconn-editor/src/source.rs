//! Files as the editor has them: read whole, saved as what changed in them, and as they were last
//! committed, through the daemon, on this machine as on the others.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use deskconn_daemon::{Daemon, Machine};
use deskconn_files::source::{
    self as files, Entry, LIST_TIMEOUT, call, is_missing, name_of, parent_of, stat, tidy, unless_stalled, write_file,
};
use serde::{Deserialize, Deserializer};
use serde_json::json;

use crate::patch::patch;

/// The largest file that's edited.
const MAX_SIZE: usize = 10 * 1024 * 1024;
/// The largest patch that's sent: it's one message, of 1 MiB at most, with its encryption. What's
/// changed more than that is written whole.
const MAX_PATCH: usize = 700 * 1024;
/// How long git has to answer, on a machine: in a large repository it takes a while.
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
/// The largest file whose last commit is asked for, as JSON has it: it comes in one message too, and
/// one that's too large closes the connection to the machine, for whatever else uses it.
const MAX_ORIGINAL: usize = 950 * 1000;
/// How many of a folder's entries are listed, at most.
pub const MAX_ENTRIES: usize = 5000;

const FILE_EDIT: &str = "com.deskconn.file.edit";
const GIT_STATUS: &str = "com.deskconn.git.status";
const GIT_ORIGINAL: &str = "com.deskconn.git.original";

/// A file's text, with `\n` at the end of each line, whatever the file has.
#[derive(Debug, PartialEq)]
pub struct Text {
    pub text: String,
    /// Whether the file's lines end in `\r\n`. A file with both is left as it is.
    pub crlf: bool,
}

impl Text {
    pub fn new(text: String) -> Self {
        let crlf = text.contains("\r\n") && text.matches('\n').count() == text.matches("\r\n").count();
        Self {
            text: if crlf { text.replace("\r\n", "\n") } else { text },
            crlf,
        }
    }

    /// The text as the file has it.
    pub fn in_file(text: &str, crlf: bool) -> String {
        if crlf {
            text.replace('\n', "\r\n")
        } else {
            text.to_owned()
        }
    }
}

/// Reads the file at path, for its rooted path too.
pub async fn load(dir: &Path, machine: &Machine, path: &str) -> Result<(String, Text)> {
    let read = async {
        let daemon = Daemon::connect(dir).await?;
        let there = stat(&daemon, machine, path).await?;
        if there.is_dir {
            bail!("it's a folder");
        }
        if !there.is_file {
            bail!("it isn't a file");
        }
        if there.size > MAX_SIZE as u64 {
            bail!("it's too large to edit");
        }
        let data = read_all(&daemon, machine, &there.path).await?;
        Ok((there.path, Text::new(as_text(data)?)))
    };
    let doing = format!("open {}", name_of(path));
    read.await.map_err(|err| tidy(err, machine, &doing))
}

async fn read_all(daemon: &Daemon, machine: &Machine, path: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    let so_far = AtomicU64::new(0);
    let read = daemon.read_file_chunks(&machine.realm, path, |chunk| {
        data.extend(chunk);
        so_far.store(data.len() as u64, Ordering::Relaxed);
        // It's grown since, or didn't say.
        if data.len() > MAX_SIZE {
            bail!("it's too large to edit");
        }
        Ok(())
    });
    unless_stalled(LIST_TIMEOUT, || so_far.load(Ordering::Relaxed), read).await?;
    Ok(data)
}

/// Saved as other text than it has, what's in such a file would be lost.
fn as_text(data: Vec<u8>) -> Result<String> {
    if data.contains(&0) {
        bail!("it isn't a text file");
    }
    String::from_utf8(data).map_err(|_| anyhow!("its text isn't in UTF-8"))
}

#[derive(Debug, PartialEq)]
pub enum Saved {
    Done,
    /// It's changed on the machine since it was read: nothing was saved.
    Changed,
    /// It's gone from the machine since.
    Gone,
}

/// Saves text to the file at path, that had original, unless it's changed since; or over what it has
/// now, whatever that is.
pub async fn save(dir: &Path, machine: &Machine, path: &str, original: &str, text: &str, over: bool) -> Result<Saved> {
    let saved = async {
        let daemon = Daemon::connect(dir).await?;
        let now = match stat(&daemon, machine, path).await {
            Ok(_) => read_all(&daemon, machine, path).await?,
            Err(err) if is_missing(&err.to_string()) && !over => return Ok(Saved::Gone),
            Err(err) if is_missing(&err.to_string()) => {
                write_file(dir, machine, path, text.as_bytes(), true).await?;
                return Ok(Saved::Done);
            }
            Err(err) => return Err(err),
        };
        if now == text.as_bytes() {
            return Ok(Saved::Done);
        }
        if now != original.as_bytes() && !over {
            return Ok(Saved::Changed);
        }
        let patch = as_text(now).map(|now| patch(&now, text));
        let Some(patch) = patch.ok().filter(|patch| patch.len() <= MAX_PATCH) else {
            write_file(dir, machine, path, text.as_bytes(), true).await?;
            return Ok(Saved::Done);
        };
        let edited = call(&daemon, machine, FILE_EDIT, json!({ "path": path, "patch": patch }));
        match unless_stalled(LIST_TIMEOUT, || 0, edited).await {
            Ok(_) => Ok(Saved::Done),
            // It changed in between.
            Err(err) if err.to_string().contains("could not be applied cleanly") => Ok(Saved::Changed),
            Err(err) => Err(err),
        }
    };
    let doing = format!("save {}", name_of(path));
    saved.await.map_err(|err| tidy(err, machine, &doing))
}

/// Saves text to a file at path, a rooted one, that's new, or that may be replaced.
pub async fn save_new(dir: &Path, machine: &Machine, path: &str, text: &str, replace: bool) -> Result<()> {
    let written = write_file(dir, machine, path, text.as_bytes(), replace).await;
    written.map_err(|err| tidy(err, machine, &format!("save {}", name_of(path))))
}

/// The rooted path of what's at path, and whether it's a folder, or a link to one.
pub async fn find(dir: &Path, machine: &Machine, path: &str) -> Result<(String, bool)> {
    let there = async {
        let daemon = Daemon::connect(dir).await?;
        stat(&daemon, machine, path).await
    };
    match there.await {
        Ok(there) => Ok((there.path, there.is_dir)),
        Err(err) => Err(tidy(err, machine, &format!("open {}", name_of(path)))),
    }
}

/// A folder, as a tree or a picker lists it.
#[derive(Clone, Debug)]
pub struct Folder {
    pub path: String,
    pub parent: Option<String>,
    /// The user's home folder there, if the machine says.
    pub home: String,
    pub entries: Vec<Entry>,
    /// Whether there are more, that aren't listed.
    pub more: bool,
}

pub async fn list(dir: &Path, machine: &Machine, path: &str) -> Result<Folder> {
    let listing = files::list(dir, machine, path, MAX_ENTRIES).await?;
    Ok(Folder {
        parent: parent_of(&listing.path),
        home: listing.home,
        path: listing.path,
        entries: listing.entries,
        more: !listing.next.is_empty(),
    })
}

/// A file as it was last committed.
#[derive(Clone, Debug, PartialEq)]
pub enum Original {
    /// It's still being asked.
    Asking,
    /// It isn't in a repository, or git ignores it.
    Unknown,
    /// It's too large to ask for.
    TooLarge,
    /// It couldn't be asked: the machine's offline, or without git's procedures.
    Failed,
    /// It's in a repository, but not committed yet.
    New,
    Committed(String),
}

/// How many bytes text takes as a string in JSON, as the daemon writes it.
fn json_size(text: &str) -> usize {
    let size = |byte| match byte {
        b'"' | b'\\' | b'\n' | b'\r' | b'\t' => 2,
        b'<' | b'>' | b'&' | 0..0x20 => 6,
        _ => 1,
    };
    text.bytes().map(size).sum()
}

/// The file at path as it was last committed. text is what it has now, for how large that may be.
// ponytail: one that was much larger as committed than it is now is still asked for, and closes the
// connection. Only the daemon can tell: it'd have to refuse to send it.
pub async fn original(dir: &Path, machine: &Machine, path: &str, text: &str) -> Result<Original> {
    #[derive(Deserialize)]
    struct Reply {
        is_repo: bool,
        #[serde(default)]
        is_new: bool,
        #[serde(default)]
        ignored: bool,
        #[serde(default)]
        content: String,
    }
    let daemon = Daemon::connect(dir).await?;
    if json_size(text) > MAX_ORIGINAL {
        return Ok(Original::TooLarge);
    }
    // A link's own content, to git, is where it leads.
    let path = stat(&daemon, machine, path).await?.target;
    let asked = call(&daemon, machine, GIT_ORIGINAL, json!({ "path": path }));
    let reply = unless_stalled(GIT_TIMEOUT, || 0, asked).await?;
    let reply: Reply = serde_json::from_slice(&reply).context("read the file's last commit")?;
    Ok(if !reply.is_repo || reply.ignored {
        Original::Unknown
    } else if reply.is_new {
        Original::New
    } else {
        Original::Committed(Text::new(reply.content).text)
    })
}

/// How git has a file, or what's in a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    New,
    Modified,
    Ignored,
}

/// What's changed in the repository that folder is in, by rooted path, with the folders it's in.
pub async fn status(dir: &Path, machine: &Machine, folder: &str) -> Result<HashMap<String, Status>> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default)]
        repo_root: String,
        #[serde(default, deserialize_with = "null_as_empty")]
        entries: Vec<Changed>,
    }
    #[derive(Deserialize)]
    struct Changed {
        path: String,
        status: String,
    }
    fn null_as_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Changed>, D::Error> {
        Ok(Option::deserialize(deserializer)?.unwrap_or_default())
    }
    let daemon = Daemon::connect(dir).await?;
    let asked = call(&daemon, machine, GIT_STATUS, json!({ "path": folder }));
    let reply = unless_stalled(GIT_TIMEOUT, || 0, asked).await?;
    let reply: Reply = serde_json::from_slice(&reply).context("read the repository's changes")?;
    let entries = reply.entries.into_iter().map(|entry| (entry.path, entry.status));
    Ok(by_path(&reply.repo_root, entries))
}

fn by_path(root: &str, entries: impl Iterator<Item = (String, String)>) -> HashMap<String, Status> {
    let mut by_path = HashMap::new();
    for (path, status) in entries {
        let status = match status.as_str() {
            "ignored" => Status::Ignored,
            "untracked" | "added" => Status::New,
            _ => Status::Modified,
        };
        if status != Status::Ignored {
            let mut above = parent_of(&path);
            while let Some(folder) = above.filter(|folder| folder.len() > root.len()) {
                above = parent_of(&folder);
                by_path.insert(folder, Status::Modified);
            }
        }
        by_path.insert(path, status);
    }
    by_path
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn line_endings_are_kept() {
        let text = Text::new("a\r\nb\r\n".to_owned());
        assert_eq!((text.text.as_str(), text.crlf), ("a\nb\n", true));
        assert_eq!(Text::in_file(&text.text, true), "a\r\nb\r\n");
        // One with both is left as it is.
        let mixed = Text::new("a\r\nb\n".to_owned());
        assert_eq!((mixed.text.as_str(), mixed.crlf), ("a\r\nb\n", false));
        assert!(!Text::new("a".to_owned()).crlf);
    }

    #[test]
    fn what_wouldnt_fit_a_message_isnt_asked_for() {
        assert_eq!(json_size("a<\n\"é"), 1 + 6 + 2 + 2 + 2);
        assert!(json_size(&"<".repeat(MAX_ORIGINAL / 6)) <= MAX_ORIGINAL);
        assert!(json_size(&"<".repeat(MAX_ORIGINAL / 6 + 1)) > MAX_ORIGINAL);
    }

    #[test]
    fn only_text_is_edited() {
        assert!(as_text(b"a\0b".to_vec()).is_err());
        assert!(as_text(vec![b'a', 0xff]).is_err());
        assert_eq!(as_text("é".into()).unwrap(), "é");
    }

    #[test]
    fn folders_show_what_changed_in_them() {
        let entries = [
            ("/r/a/b/c.rs", "modified"),
            ("/r/a/new", "untracked"),
            ("/r/target/x", "ignored"),
        ];
        let status = by_path(
            "/r",
            entries.map(|(path, status)| (path.into(), status.into())).into_iter(),
        );
        assert_eq!(status["/r/a/b/c.rs"], Status::Modified);
        assert_eq!((status["/r/a"], status["/r/a/b"]), (Status::Modified, Status::Modified));
        assert_eq!(status["/r/a/new"], Status::New);
        assert!(!status.contains_key("/r") && !status.contains_key("/r/target"));
    }

    /// A folder of its own, removed after.
    struct Temporary(std::path::PathBuf);

    impl Temporary {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("deskconn-editor-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        fn path(&self, name: &str) -> String {
            self.0.join(name).to_str().unwrap().to_owned()
        }
    }

    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// This machine, as it's attached or not.
    fn this_machines() -> (std::path::PathBuf, Vec<Machine>) {
        let dir = deskconn_daemon::config_dir().unwrap();
        let machine = deskconn_daemon::machines(&dir).unwrap().remove(0);
        let mut itself = machine.clone();
        itself.realm = deskconn_daemon::THIS_MACHINE_REALM.to_owned();
        (dir, vec![machine, itself])
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn saves_only_over_what_it_read() {
        let (dir, machines) = this_machines();
        for machine in &machines {
            let folder = Temporary::new("save");
            let path = folder.path("a.sh");
            let old = "one\r\ntwo é\r\n".repeat(2000);
            std::fs::write(&path, &old).unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("a.sh", folder.path("link")).unwrap();

            let (opened, text) = load(&dir, machine, &folder.path("link")).await.unwrap();
            assert_eq!((opened.as_str(), text.crlf), (folder.path("link").as_str(), true));
            let new = Text::in_file(&text.text.replace("two", "2 +%"), true);
            let saved = save(&dir, machine, &opened, &old, &new, false).await.unwrap();
            assert_eq!(saved, Saved::Done);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), new);

            std::fs::write(&path, "else").unwrap();
            let saved = save(&dir, machine, &opened, &new, "mine", false).await.unwrap();
            assert_eq!(saved, Saved::Changed);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "else");
            save(&dir, machine, &opened, &new, "mine", true).await.unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");

            // Too much for a patch: it's written whole, through the link, as executable as it was.
            let large = "a line of it %\n".repeat(200_000);
            save(&dir, machine, &opened, "mine", &large, false).await.unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), large);
            assert!(std::fs::symlink_metadata(&opened).unwrap().is_symlink());
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o755);

            std::fs::remove_file(&path).unwrap();
            let saved = save(&dir, machine, &path, &large, "back", false).await.unwrap();
            assert_eq!(saved, Saved::Gone);
            save(&dir, machine, &path, &large, "back", true).await.unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "back");
        }
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn new_files_replace_others_only_when_told() {
        let (dir, machines) = this_machines();
        for machine in &machines {
            let folder = Temporary::new("new");
            let path = folder.path("new.txt");
            save_new(&dir, machine, &path, "", false).await.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"");
            assert!(save_new(&dir, machine, &path, "b", false).await.is_err());
            save_new(&dir, machine, &path, "b", true).await.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"b");
            assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 1);
            assert!(load(&dir, machine, &folder.path("")).await.is_err());
            assert!(find(&dir, machine, &folder.path("")).await.unwrap().1);
            // However it's typed, it's the one path.
            let typed = folder.path("../").to_owned() + name_of(&folder.path("")) + "//new.txt";
            assert_eq!(find(&dir, machine, &typed).await.unwrap(), (path, false));
        }
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn knows_what_git_has() {
        let (dir, machines) = this_machines();
        let folder = Temporary::new("git");
        let git = |args: &[&str]| {
            let git = std::process::Command::new("git")
                .args(["-c", "user.name=a", "-c", "user.email=a@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(&folder.0)
                .output()
                .unwrap();
            assert!(git.status.success(), "{git:?}");
        };
        git(&["init", "-q"]);
        std::fs::create_dir(folder.path("src")).unwrap();
        std::fs::write(folder.path("src/a"), "old\n").unwrap();
        std::fs::write(folder.path(".gitignore"), "ignored\n").unwrap();
        std::os::unix::fs::symlink("src/a", folder.path("link")).unwrap();
        let large = "<&>\t\"\\é\n".repeat(MAX_ORIGINAL / json_size("<&>\t\"\\é\n"));
        std::fs::write(folder.path("large"), &large).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "a"]);
        std::fs::write(folder.path("src/a"), "new\n").unwrap();
        std::fs::write(folder.path("b"), "").unwrap();
        std::fs::write(folder.path("ignored"), "").unwrap();
        for machine in &machines {
            let original = async |name: &str| original(&dir, machine, &folder.path(name), "").await.unwrap();
            assert_eq!(original("src/a").await, Original::Committed("old\n".to_owned()));
            assert_eq!(original("link").await, Original::Committed("old\n".to_owned()));
            // As large as is asked for.
            assert_eq!(original("large").await, Original::Committed(large.clone()));
            assert_eq!(original("b").await, Original::New);
            assert_eq!(original("ignored").await, Original::Unknown);
            let status = status(&dir, machine, &folder.path("")).await.unwrap();
            assert_eq!(status[&folder.path("src/a")], Status::Modified);
            assert_eq!(status[&folder.path("src")], Status::Modified);
            assert_eq!(status[&folder.path("b")], Status::New);
            assert_eq!(status[&folder.path("ignored")], Status::Ignored);
        }
    }
}
