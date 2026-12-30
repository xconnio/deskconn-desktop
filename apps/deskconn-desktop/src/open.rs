//! `deskconn-desktop PATH`: a file or folder of this machine, to open in the editor; or a link to one
//! of any machine, as DeskConn Terminal opens.

use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use deskconn_daemon::{Daemon, Machine};
use deskconn_terminal::OpenPath;
use tokio::sync::mpsc;

/// Where the daemon gives a terminal session's shell the session's ID.
const SESSION: &str = "DESKCONN_SESSION_ID";
/// How long the daemon has to hand the path to the device, whose connection may have stalled.
const TIMEOUT: Duration = Duration::from_secs(15);
/// How long a copy of the app that's running has to take the path.
const WINDOW_TIMEOUT: Duration = Duration::from_secs(2);

pub enum Args {
    /// The app's to be run, and to open the path, if there's one.
    App(Option<OpenPath>),
    /// The path was sent to where it's opened.
    Sent,
}

/// Takes the path given, if there's one. In a DeskConn terminal it's sent to the device showing that,
/// which may not be this one; elsewhere to the app if it's running, and it's for the app run here if not.
pub fn from_args() -> Result<Args> {
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next() else {
        return Ok(Args::App(None));
    };
    if args.next().is_some() {
        bail!("it opens one file or folder at a time");
    }
    if let Some(link) = path.to_str().filter(|path| path.starts_with("deskconn://")) {
        return open_here(OpenPath::from_link(link, machines()?)?);
    }
    let path = rooted(Path::new(&path))?;
    let session = std::env::var(SESSION).unwrap_or_default();
    if session.is_empty() {
        let machine = machines()?.into_iter().next().context("this machine isn't listed")?;
        return open_here(OpenPath { machine, path });
    }
    let dir = deskconn_daemon::config_dir()?;
    deskconn_daemon::runtime().block_on(async {
        let sent = async { Daemon::connect(&dir).await?.open_on_device(&session, &path).await };
        tokio::time::timeout(TIMEOUT, sent)
            .await
            .unwrap_or_else(|_| Err(anyhow!("the device showing this terminal didn't answer")))
    })?;
    Ok(Args::Sent)
}

/// Opens it in the app if it's running, or else in the one run here.
fn open_here(open: OpenPath) -> Result<Args> {
    if sockets().is_some_and(|dir| send(&dir, &open.link())) {
        return Ok(Args::Sent);
    }
    Ok(Args::App(Some(open)))
}

/// A path that's there, from the root.
fn rooted(path: &Path) -> Result<String> {
    let shown = path.display();
    std::fs::metadata(path).with_context(|| format!("open {shown}"))?;
    let rooted = std::path::absolute(path).with_context(|| format!("open {shown}"))?;
    let rooted = rooted
        .to_str()
        .with_context(|| format!("open {shown}: its name isn't in UTF-8"))?;
    Ok(rooted.to_owned())
}

fn machines() -> Result<Vec<Machine>> {
    deskconn_daemon::machines(&deskconn_daemon::config_dir()?)
}

/// Where the copies of the app that are running listen, each on a socket named after its process.
fn sockets() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("deskconn-desktop").join("running"))
}

/// What other runs of the app send this one to open, until the socket is dropped. Failing
/// is only said, as the app does without.
pub fn listen() -> (Option<Socket>, mpsc::UnboundedReceiver<OpenPath>) {
    let (opens, received) = mpsc::unbounded_channel();
    let open = move |link: String| {
        let open = machines().and_then(|machines| OpenPath::from_link(&link, machines));
        open.is_ok_and(|open| opens.send(open).is_ok())
    };
    let socket = sockets().context("no configuration directory");
    let socket = socket.and_then(|dir| serve(&dir, open));
    if let Err(err) = &socket {
        eprintln!("listen for paths to open: {err:#}");
    }
    (socket.ok(), received)
}

/// Removes the socket's file once it's dropped.
pub struct Socket(PathBuf);

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Listens in dir, giving open each link that's sent, which says whether it took it.
fn serve(dir: &Path, open: impl Fn(String) -> bool + Send + 'static) -> Result<Socket> {
    std::fs::create_dir_all(dir)?;
    let socket = Socket(dir.join(std::process::id().to_string()));
    // One left by a process that had the ID before.
    let _ = std::fs::remove_file(&socket.0);
    let listener = UnixListener::bind(&socket.0)?;
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut link = String::new();
            let read = stream
                .set_read_timeout(Some(WINDOW_TIMEOUT))
                .and_then(|()| stream.read_to_string(&mut link));
            if read.is_ok() && open(link) {
                let _ = stream.write_all(b"1");
            }
        }
    });
    Ok(socket)
}

/// Sends link to a copy of the app that listens in dir. Returns whether one took it.
fn send(dir: &Path, link: &str) -> bool {
    let sockets = std::fs::read_dir(dir).into_iter().flatten().flatten();
    sockets.map(|socket| socket.path()).any(|socket| {
        let sent = UnixStream::connect(&socket).and_then(|mut stream| {
            stream.set_read_timeout(Some(WINDOW_TIMEOUT))?;
            stream.write_all(link.as_bytes())?;
            stream.shutdown(Shutdown::Write)?;
            stream.read_exact(&mut [0])
        });
        // One that was killed leaves its socket.
        if sent
            .as_ref()
            .is_err_and(|err| err.kind() == ErrorKind::ConnectionRefused)
        {
            let _ = std::fs::remove_file(&socket);
        }
        sent.is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_from_the_root_and_there() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(
            rooted(Path::new("Cargo.toml")).unwrap(),
            here.join("Cargo.toml").to_str().unwrap()
        );
        assert_eq!(rooted(Path::new(".")).unwrap(), here.to_str().unwrap());
        let missing = format!("{:#}", rooted(Path::new("not-there")).unwrap_err());
        assert!(missing.starts_with("open not-there: "), "{missing}");
    }

    #[test]
    fn a_link_is_sent_to_a_copy_that_runs() {
        let dir = std::env::temp_dir().join(format!("deskconn-open-{}", std::process::id()));
        assert!(!send(&dir, "a link"), "none has run");
        std::fs::create_dir_all(&dir).unwrap();
        let killed = dir.join("killed");
        drop(UnixListener::bind(&killed).unwrap());

        let (links, received) = std::sync::mpsc::channel();
        let socket = serve(&dir, move |link| links.send(link).is_ok()).unwrap();
        assert!(send(&dir, "a link"));
        assert_eq!(received.recv().unwrap(), "a link");
        drop(received);
        assert!(!send(&dir, "a link"), "it's no longer taken");
        assert!(!killed.exists());
        drop(socket);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir(&dir).unwrap();
    }
}
