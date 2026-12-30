//! A tab's persistent terminal session on a machine.
//!
//! The session runs on the machine and outlives its connection: when the connection is lost,
//! it's attached again and only the output missed in the meantime is restored. An attachment
//! over the Hub moves, quietly, to a direct path once the daemon has one.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use tokio::io::WriteHalf;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout};
use xconn::rawsocket::BoxStream;

use crate::daemon::Daemon;
use crate::protocol::{self, ControlMsg, Keys, Message};

/// How often an idle attachment pings, to keep the machine from timing it out.
const PING_INTERVAL: Duration = Duration::from_secs(10);
/// How long setting up an attachment may take.
const SETUP_TIMEOUT: Duration = Duration::from_secs(15);
/// How long closing a terminal waits for the machine to say whether something runs in it.
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a lost connection is tried again.
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const RETRY_MAX: Duration = Duration::from_secs(5);
/// How long a create given up on is still waited for, to end the session it may yet start.
const ABANDONED_CREATE_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// How long an attachment over the Hub first waits to check for a direct path, and the
/// longest it waits between checks.
const DIRECT_CHECK_MIN: Duration = Duration::from_secs(1);
const DIRECT_CHECK_MAX: Duration = Duration::from_secs(30);
/// The most input one frame carries, well within the machine's limit on a frame.
const INPUT_MAX: usize = 32 * 1024;

/// What a session tells its tab.
#[derive(Debug)]
pub enum Event {
    /// The session started on the machine, with its ID.
    Started(String),
    /// Output for the terminal.
    Output(Vec<u8>),
    /// The connection was lost, and is being restored.
    Reconnecting,
    /// A snapshot is about to restore the screen and modes.
    Restoring { history_gap: bool },
    /// The attachment is ready for input, with its direct-path status if known.
    Connected(Option<bool>),
    /// A file or folder on the machine is to be opened here, by its path.
    Open(String),
    /// The shell exited, with its status, or the tab ended the session. The tab closes
    /// either way.
    #[allow(dead_code)]
    Exited(i32),
    /// Another client took the session over.
    Displaced,
    /// The session couldn't be started: the machine is offline or the daemon couldn't reach it.
    StartFailed(String),
    /// An established session's connection couldn't be restored.
    Failed(String),
}

/// What a tab tells its session.
pub enum Command {
    Input(Vec<u8>),
    Resize {
        cols: u16,
        rows: u16,
    },
    /// Ends the session, and the shell with it.
    Terminate,
}

/// Where a new session's shell starts: in dir if it's set, else in the directory of
/// prev_session's shell if that's set and can be found, else home.
#[derive(Clone, Default)]
pub struct StartIn {
    pub dir: String,
    pub prev_session: String,
}

/// Why a session's run ended in an error: before it started, or after it did.
enum Failure {
    Start(anyhow::Error),
    Runtime(anyhow::Error),
}

/// Runs a new session on the machine of realm until it ends, taking the tab's commands and
/// sending it events, its shell started where start says. Its last event is Exited, Displaced,
/// StartFailed or Failed.
pub async fn run(
    dir: PathBuf,
    realm: String,
    start: StartIn,
    cols: u16,
    rows: u16,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Event>,
) {
    let mut session = Session {
        dir,
        realm,
        cols,
        rows,
        id: String::new(),
        token: String::new(),
    };
    match session.run(start, &mut commands, &events).await {
        Ok(end) => {
            let _ = events.send(end);
        }
        Err(Failure::Start(err)) => {
            // Nothing is left running on the machine: the tab may start another session.
            session.terminate().await;
            let _ = events.send(Event::StartFailed(format!("{err:#}")));
        }
        Err(Failure::Runtime(err)) => {
            let _ = events.send(Event::Failed(format!("{err:#}")));
            // The session may still run on the machine: it's ended once the tab is closed.
            while let Some(command) = commands.recv().await {
                if let Command::Terminate = command {
                    break;
                }
            }
            session.terminate().await;
        }
    }
}

struct Session {
    dir: PathBuf,
    realm: String,
    cols: u16,
    rows: u16,
    /// The session's ID and its attachment's token, once it's started.
    id: String,
    token: String,
}

/// An open attachment to the session.
struct Attachment {
    keys: Keys,
    writer: WriteHalf<BoxStream>,
    /// The messages read from the stream, ending with an error when it does.
    messages: mpsc::Receiver<Result<Message>>,
    reply: ControlMsg,
    /// Whether the daemon's connection to the machine took a direct path, rather than the Hub.
    direct: Option<bool>,
}

impl Session {
    /// Runs the session until it ends, returning how.
    async fn run(
        &mut self,
        start: StartIn,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<Event, Failure> {
        let create = ControlMsg {
            op: protocol::OP_CREATE.into(),
            dir: start.dir,
            prev_session: start.prev_session,
            ..Default::default()
        };
        let mut attachment = self.attach(create).await.map_err(Failure::Start)?;
        let _ = events.send(Event::Started(self.id.clone()));
        // A new session has no screen to restore; after a reconnect, the snapshot redraws it.
        let mut restore_from = None;
        loop {
            let seen = match self.serve(&mut attachment, restore_from, commands, events).await {
                Ok(end) => return Ok(end),
                Err(seen) => seen,
            };
            let _ = events.send(Event::Reconnecting);
            attachment = match self.reconnect(seen, commands).await.map_err(Failure::Runtime)? {
                Ok(attachment) => attachment,
                Err(end) => return Ok(end),
            };
            restore_from = Some(seen);
        }
    }

    /// Opens a stream to the machine's terminal sessions and makes req on it, returning the
    /// attachment it starts, if any.
    async fn attach(&mut self, mut req: ControlMsg) -> Result<Attachment> {
        req.cols = self.cols;
        req.rows = self.rows;
        let create = req.op == protocol::OP_CREATE;
        let (dir, realm) = (self.dir.clone(), self.realm.clone());
        let mut pending = tokio::spawn(async move { request(&dir, &realm, &req).await });
        let attachment = match timeout(SETUP_TIMEOUT, &mut pending).await {
            Ok(joined) => joined.map_err(|err| anyhow!("the request failed: {err}"))??,
            Err(_) => {
                if create {
                    // The machine may still start the session: then, it's ended, so that a
                    // retry doesn't leave it running with nothing attached.
                    let (dir, realm) = (self.dir.clone(), self.realm.clone());
                    tokio::spawn(async move {
                        if let Ok(Ok(Ok(attachment))) = timeout(ABANDONED_CREATE_TIMEOUT, pending).await {
                            terminate(&dir, &realm, &attachment.reply.session).await;
                        }
                    });
                } else {
                    pending.abort();
                }
                bail!("the machine didn't answer in time");
            }
        };
        self.id.clone_from(&attachment.reply.session);
        self.token.clone_from(&attachment.reply.token);
        Ok(attachment)
    }

    /// Serves an attachment until the session ends, or the connection does (Err, with the
    /// output offset the terminal has seen up to). Unless restore_from is set, the snapshot the
    /// output starts with isn't shown. An attachment over the Hub is replaced by one over a
    /// direct path once the daemon has one.
    async fn serve(
        &mut self,
        attachment: &mut Attachment,
        restore_from: Option<u64>,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        events: &mpsc::UnboundedSender<Event>,
    ) -> Result<Event, u64> {
        let mut seen = restore_from.unwrap_or(attachment.reply.offset);
        let mut snapshot = attachment.reply.snapshot;
        let mut restoring = restore_from.is_some() && snapshot > 0;
        let mut ping = tokio::time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        if restoring {
            let _ = events.send(Event::Restoring {
                history_gap: attachment.reply.history_gap,
            });
        } else {
            seen = attachment.reply.offset;
            let _ = events.send(Event::Connected(attachment.direct));
        }
        let mut direct_wait = DIRECT_CHECK_MIN;
        let direct_check = sleep(direct_wait);
        tokio::pin!(direct_check);
        loop {
            let sent = tokio::select! {
                message = attachment.messages.recv() => match message {
                    Some(Ok(Message::Data(data))) => {
                        let n = snapshot.min(data.len());
                        snapshot -= n;
                        let shown = if restoring { &data[..] } else { &data[n..] };
                        if !shown.is_empty() {
                            let _ = events.send(Event::Output(shown.to_vec()));
                        }
                        if restoring && snapshot == 0 {
                            restoring = false;
                            seen = attachment.reply.offset;
                            let _ = events.send(Event::Connected(attachment.direct));
                        }
                        seen += (data.len() - n) as u64;
                        Ok(())
                    }
                    Some(Ok(Message::Control(msg))) => match msg.op.as_str() {
                        protocol::OP_EXIT => return Ok(Event::Exited(msg.exit_code.unwrap_or(0))),
                        protocol::OP_DISPLACED => return Ok(Event::Displaced),
                        protocol::OP_OPEN => {
                            let _ = events.send(Event::Open(msg.path));
                            Ok(())
                        }
                        _ => Ok(()),
                    },
                    Some(Err(err)) => Err(err),
                    None => Err(anyhow!("the connection closed")),
                },
                command = commands.recv() => match command {
                    Some(Command::Input(_)) if restoring => Ok(()),
                    Some(Command::Input(data)) => attachment.send_input(&data).await,
                    Some(Command::Resize { cols, rows }) => {
                        (self.cols, self.rows) = (cols, rows);
                        attachment
                            .send_control(ControlMsg { op: protocol::OP_SIZE.into(), cols, rows, ..Default::default() })
                            .await
                    }
                    Some(Command::Terminate) | None => {
                        self.terminate().await;
                        return Ok(Event::Exited(0));
                    }
                },
                _ = ping.tick() => {
                    attachment.send_control(ControlMsg { op: protocol::OP_PING.into(), ..Default::default() }).await
                }
                _ = &mut direct_check, if attachment.direct == Some(false) && snapshot == 0 => {
                    // Keys typed while moving wait in commands, for the attachment moved to.
                    if let Some(moved) = self.move_direct(seen).await {
                        *attachment = moved;
                        snapshot = attachment.reply.snapshot;
                        // Skip the snapshot if the terminal already has all the output.
                        restoring = attachment.reply.offset != seen && snapshot > 0;
                        if restoring {
                            let _ = events.send(Event::Restoring { history_gap: attachment.reply.history_gap });
                        } else {
                            seen = attachment.reply.offset;
                            let _ = events.send(Event::Connected(attachment.direct));
                        }
                        direct_wait = DIRECT_CHECK_MIN;
                    } else {
                        direct_wait = (direct_wait * 2).min(DIRECT_CHECK_MAX);
                    }
                    direct_check.as_mut().reset(Instant::now() + direct_wait);
                    Ok(())
                }
            };
            if let Err(err) = sent {
                log(&format!("connection to session {} lost: {err:#}", self.id));
                return Err(seen);
            }
        }
    }

    /// Attaches to the session again over a direct path, if the daemon has one now, from the
    /// output offset seen. The machine displaces the attachment it replaces.
    async fn move_direct(&mut self, seen: u64) -> Option<Attachment> {
        let direct = async {
            let daemon = Daemon::connect(&self.dir).await?;
            daemon.direct(&self.realm).await
        };
        match timeout(SETUP_TIMEOUT, direct).await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => return None,
            Ok(Err(err)) => {
                log(&format!("could not check for a direct path: {err:#}"));
                return None;
            }
            Err(_) => return None,
        }
        let req = ControlMsg {
            op: protocol::OP_ATTACH.into(),
            session: self.id.clone(),
            token: self.token.clone(),
            since: Some(seen),
            ..Default::default()
        };
        match self.attach(req).await {
            Ok(attachment) => Some(attachment),
            Err(err) => {
                log(&format!("could not move session {} to a direct path: {err:#}", self.id));
                None
            }
        }
    }

    /// Attaches to the session again, until it's attached, it ends for the tab (Ok(Err), with
    /// how: the tab ended it, or another client took it over), it's refused, or the time for
    /// it runs out. Input meanwhile is dropped: the session might not get it.
    async fn reconnect(
        &mut self,
        seen: u64,
        commands: &mut mpsc::UnboundedReceiver<Command>,
    ) -> Result<Result<Attachment, Event>> {
        let deadline = Instant::now() + RECONNECT_TIMEOUT;
        let mut wait = Duration::from_millis(250);
        loop {
            let req = ControlMsg {
                op: protocol::OP_ATTACH.into(),
                session: self.id.clone(),
                token: self.token.clone(),
                since: Some(seen),
                ..Default::default()
            };
            let err = match self.attach(req).await {
                Ok(attachment) => return Ok(Ok(attachment)),
                Err(err) => err,
            };
            match err.downcast_ref::<Refused>() {
                Some(refused) if refused.code == protocol::ERR_NOT_FOUND => {
                    self.id.clear();
                    bail!("the session has ended");
                }
                Some(refused) if refused.code == protocol::ERR_ATTACHED => return Ok(Err(Event::Displaced)),
                Some(refused) if refused.code != protocol::ERR_UNAVAILABLE => return Err(err),
                _ => {}
            }
            if Instant::now() + wait > deadline {
                return Err(err.context("could not reconnect to the session"));
            }
            let retry = sleep(wait);
            tokio::pin!(retry);
            loop {
                tokio::select! {
                    _ = &mut retry => break,
                    command = commands.recv() => match command {
                        Some(Command::Resize { cols, rows }) => (self.cols, self.rows) = (cols, rows),
                        Some(Command::Input(_)) => {}
                        Some(Command::Terminate) | None => {
                            self.terminate().await;
                            return Ok(Err(Event::Exited(0)));
                        }
                    },
                }
            }
            wait = (wait * 2).min(RETRY_MAX);
        }
    }

    /// Ends the session and its processes, if the machine can be reached.
    async fn terminate(&self) {
        terminate(&self.dir, &self.realm, &self.id).await;
    }
}

/// Ends session id on realm's machine and its processes, if the machine can be reached.
async fn terminate(dir: &std::path::Path, realm: &str, id: &str) {
    if id.is_empty() {
        return;
    }
    let req = ControlMsg {
        op: protocol::OP_TERMINATE.into(),
        session: id.to_owned(),
        ..Default::default()
    };
    match timeout(SETUP_TIMEOUT, request(dir, realm, &req)).await {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => log(&format!("could not end session {id}: {err:#}")),
        Err(_) => log(&format!("could not end session {id}: the machine didn't answer")),
    }
}

/// Whether a program other than the shell has session id's terminal, on realm's machine; None if
/// the machine can't tell, or doesn't in time.
pub async fn busy(dir: &std::path::Path, realm: &str, id: &str) -> Option<bool> {
    let req = ControlMsg {
        op: protocol::OP_LIST.into(),
        ..Default::default()
    };
    match timeout(BUSY_TIMEOUT, request(dir, realm, &req)).await {
        Ok(Ok(listed)) => listed.reply.sessions.iter().find(|session| session.id == id)?.busy,
        Ok(Err(err)) => {
            log(&format!("could not check what runs in session {id}: {err:#}"));
            None
        }
        Err(_) => None,
    }
}

/// Opens a stream to the terminal sessions of realm's machine, through the daemon of dir,
/// and makes req on it. A refusal is a [`Refused`] error.
async fn request(dir: &std::path::Path, realm: &str, req: &ControlMsg) -> Result<Attachment> {
    let daemon = Daemon::connect(dir).await?;
    let direct = daemon.direct(realm).await.ok();
    let mut stream = daemon.open_terminal(realm).await?;
    let keys = protocol::exchange_keys(&mut stream).await?;
    protocol::write_frame(&mut stream, &keys.seal_control(req)?).await?;
    let reply = match keys.open(&protocol::read_frame(&mut stream).await?)? {
        Message::Control(reply) => *reply,
        Message::Data(_) => bail!("unexpected reply from the machine"),
    };
    if !reply.error.is_empty() || !reply.code.is_empty() {
        return Err(Refused {
            code: reply.code,
            message: reply.error,
        }
        .into());
    }

    let (mut reader, writer) = tokio::io::split(stream);
    let (tx, messages) = mpsc::channel(64);
    let reader_keys = keys.clone();
    tokio::spawn(async move {
        // The daemon's session carries the stream: it's kept as long as the stream is read.
        let _daemon = daemon;
        loop {
            let message = match protocol::read_frame(&mut reader).await {
                Ok(frame) => reader_keys.open(&frame),
                Err(err) => Err(err),
            };
            let failed = message.is_err();
            if tx.send(message).await.is_err() || failed {
                return;
            }
        }
    });
    Ok(Attachment {
        keys,
        writer,
        messages,
        reply,
        direct,
    })
}

impl Attachment {
    async fn send_input(&mut self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(INPUT_MAX) {
            protocol::write_frame(&mut self.writer, &self.keys.seal(protocol::KIND_DATA, chunk)?).await?;
        }
        Ok(())
    }

    async fn send_control(&mut self, msg: ControlMsg) -> Result<()> {
        protocol::write_frame(&mut self.writer, &self.keys.seal_control(&msg)?).await
    }
}

/// The machine refusing a request, with its code.
#[derive(Debug)]
struct Refused {
    code: String,
    message: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refused {}

fn log(message: &str) {
    eprintln!("deskconn-terminal: {message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asks what runs in a new session on this machine. Needs a running daemon that tells.
    #[tokio::test]
    #[ignore = "needs a running deskconn daemon"]
    async fn tells_whether_a_session_is_busy() {
        let dir = crate::daemon::config_dir().unwrap();
        let realm = crate::daemon::machines(&dir).unwrap().remove(0).realm;
        let (commands, rx) = mpsc::unbounded_channel();
        let (tx, mut events) = mpsc::unbounded_channel();
        let session = tokio::spawn(run(dir.clone(), realm.clone(), StartIn::default(), 80, 24, rx, tx));
        let Some(Event::Started(id)) = events.recv().await else {
            panic!("the session didn't start");
        };
        let becomes = async |want| {
            for _ in 0..50 {
                if busy(&dir, &realm, &id).await == Some(want) {
                    return true;
                }
                sleep(Duration::from_millis(100)).await;
            }
            false
        };
        let idle = becomes(false).await;
        commands.send(Command::Input(b"sleep 1000\r".to_vec())).unwrap();
        let running = becomes(true).await;
        commands.send(Command::Input(b"\x03".to_vec())).unwrap();
        let idle_again = becomes(false).await;
        commands.send(Command::Terminate).unwrap();
        session.await.unwrap();
        assert_eq!((idle, running, idle_again), (true, true, true));
    }

    /// Opens a path from a new session on this machine. Needs a running daemon that can.
    #[tokio::test]
    #[ignore = "needs a running deskconn daemon"]
    async fn opens_a_path() {
        let dir = crate::daemon::config_dir().unwrap();
        let realm = crate::daemon::machines(&dir).unwrap().remove(0).realm;
        let daemon = crate::daemon::Daemon::connect(&dir).await.unwrap();
        let (commands, rx) = mpsc::unbounded_channel();
        let (tx, mut events) = mpsc::unbounded_channel();
        let running = tokio::spawn(run(dir, realm, StartIn::default(), 80, 24, rx, tx));
        let mut session = String::new();
        let path = loop {
            match timeout(Duration::from_secs(30), events.recv()).await.unwrap().unwrap() {
                Event::Started(id) => session = id,
                Event::Connected(_) => daemon.open_on_device(&session, "/tmp/a b").await.unwrap(),
                Event::Open(path) => break path,
                _ => {}
            }
        };
        commands.send(Command::Terminate).unwrap();
        running.await.unwrap();
        assert_eq!(path, "/tmp/a b");
    }

    /// Runs a command in a new session on this machine. Needs a running daemon.
    #[tokio::test]
    #[ignore = "needs a running deskconn daemon"]
    async fn runs_a_command() {
        let dir = crate::daemon::config_dir().unwrap();
        let machine = crate::daemon::machines(&dir).unwrap().remove(0);
        let (commands, rx) = mpsc::unbounded_channel();
        let (tx, mut events) = mpsc::unbounded_channel();
        tokio::spawn(run(dir, machine.realm, StartIn::default(), 80, 24, rx, tx));
        commands
            .send(Command::Input(b"echo deskconn-$((6*7)); exit 3\r".to_vec()))
            .unwrap();

        let mut output = Vec::new();
        let end = loop {
            match timeout(Duration::from_secs(30), events.recv()).await.unwrap().unwrap() {
                Event::Output(data) => output.extend(data),
                Event::Started(_) | Event::Reconnecting | Event::Restoring { .. } | Event::Connected(_) => {}
                end => break end,
            }
        };
        assert!(String::from_utf8_lossy(&output).contains("deskconn-42"), "{output:?}");
        assert!(matches!(end, Event::Exited(3)), "{end:?}");
    }
}
