//! Playing a machine's videos and audio in the system's player, which streams them from here: the
//! app serves each on this computer alone, at an address only the player is given.

use std::collections::HashMap;
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use deskconn_daemon::Machine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::kind;
use crate::source::{Entry, FileReader};

/// How long a request's head is, at most, and how long it has to come.
const HEAD: usize = 16 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

/// A file that's served.
struct Served {
    reader: Arc<FileReader>,
    size: u64,
    content_type: &'static str,
    /// What its address starts with, which can't be guessed.
    secret: String,
}

/// Serves a file of machine for a player, for its address.
///
// ponytail: it's served until the app quits, as there's no telling when a player is done with it.
pub async fn serve(dir: &Path, machine: &Machine, entry: Entry) -> Result<String> {
    let content_type = kind::media_type(&entry.name).context("it can't be played")?;
    // For what keeps it from being read to be told here, rather than by the player.
    let reader = FileReader::open(dir, machine, &entry).await?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.context("serve the file")?;
    let mut secret = [0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut secret)?;
    let secret: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
    let address = format!(
        "http://127.0.0.1:{}/{secret}/{}",
        listener.local_addr()?.port(),
        escape(&entry.name)
    );
    let served = Arc::new(Served {
        reader,
        size: entry.size,
        content_type,
        secret,
    });
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let served = served.clone();
                    // One that fails is the player's to ask for again.
                    tokio::spawn(async move { respond(stream, &served).await });
                }
                // Out of files, say: some are closed in a while.
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    });
    Ok(address)
}

/// Answers a player's request with the file, or the part of it asked for.
async fn respond(mut stream: TcpStream, served: &Served) -> Result<()> {
    let head = tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut stream)).await??;
    let size = served.size;
    let (status, range) = match parse(&head, &served.secret) {
        Err(status) => (status, 0..0),
        Ok(None) => ("200 OK", 0..size),
        Ok(Some(asked)) => match range(asked, size) {
            Some(range) => ("206 Partial Content", range),
            None => ("416 Range Not Satisfiable", 0..0),
        },
    };
    let mut reply = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        range.end - range.start
    );
    if status.starts_with('2') {
        reply += &format!(
            "Content-Type: {}\r\nAccept-Ranges: bytes\r\nX-Content-Type-Options: nosniff\r\n",
            served.content_type
        );
    }
    if status.starts_with("206") {
        reply += &format!("Content-Range: bytes {}-{}/{size}\r\n", range.start, range.end - 1);
    } else if status.starts_with("416") {
        reply += &format!("Content-Range: bytes */{size}\r\n");
    }
    stream.write_all((reply + "\r\n").as_bytes()).await?;
    if !head.starts_with("HEAD ") && !range.is_empty() {
        served.reader.read(range, &mut stream).await?;
    }
    stream.shutdown().await?;
    Ok(())
}

async fn read_head(stream: &mut TcpStream) -> Result<String> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() == HEAD {
            bail!("the request is too long");
        }
        head.push(stream.read_u8().await?);
    }
    Ok(String::from_utf8(head)?)
}

/// The range a request asks for, if it does, or the status that refuses it.
fn parse<'a>(head: &'a str, secret: &str) -> Result<Option<&'a str>, &'static str> {
    let mut lines = head.lines();
    let mut words = lines.next().unwrap_or_default().split(' ');
    if !matches!(words.next(), Some("GET" | "HEAD")) {
        return Err("405 Method Not Allowed");
    }
    let path = words.next().unwrap_or_default().strip_prefix('/');
    if path.and_then(|path| path.split_once('/')).map(|(first, _)| first) != Some(secret) {
        return Err("404 Not Found");
    }
    let headers: HashMap<_, _> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim()))
        .collect();
    // Several ranges at once may be answered with the whole file.
    let range = headers.get("range").and_then(|range| range.strip_prefix("bytes="));
    Ok(range.filter(|range| !range.contains(',')))
}

/// The bytes that "0-99", "100-" or "-100", the last of them, are of a file of size.
fn range(asked: &str, size: u64) -> Option<Range<u64>> {
    let (first, last) = asked.split_once('-')?;
    let range = if first.is_empty() {
        size.saturating_sub(last.parse().ok()?)..size
    } else if last.is_empty() {
        first.parse().ok()?..size
    } else {
        first.parse().ok()?..last.parse::<u64>().ok()?.saturating_add(1).min(size)
    };
    (range.start < range.end).then_some(range)
}

/// A name as an address has it.
fn escape(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => char::from(byte).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// Opens address in the player the system has for videos, or for audio, if there's one it can be
/// opened in.
#[cfg(target_os = "linux")]
pub fn open_in_player(address: &str, is_video: bool) -> bool {
    // By the most common of each: any player of it plays the others.
    let kind = if is_video { "video/mp4" } else { "audio/mpeg" };
    let player = Command::new("xdg-mime").args(["query", "default", kind]).output();
    let player = player.map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
    player.is_ok_and(|player| !player.is_empty() && run(Command::new("gtk-launch").args([&player, address])))
}

/// Opens address in a player, if there's one.
///
// ponytail: these rather than the one picked for the file's kind, which only LaunchServices tells.
#[cfg(not(target_os = "linux"))]
pub fn open_in_player(address: &str, _is_video: bool) -> bool {
    ["VLC", "QuickTime Player"]
        .iter()
        .any(|player| run(Command::new("open").args(["-a", player, address])))
}

fn run(command: &mut Command) -> bool {
    let status = command.stdout(Stdio::null()).stderr(Stdio::null()).status();
    status.is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_requests_with_the_secret_are_answered() {
        let get = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: a\r\nRANGE: bytes=5-\r\n\r\n");
        assert_eq!(parse(&get("/abc/a.mp4"), "abc"), Ok(Some("5-")));
        assert_eq!(parse("HEAD /abc/ HTTP/1.1\r\n\r\n", "abc"), Ok(None));
        for path in ["/", "/abc", "/ab/a.mp4", "/abcd/a.mp4", "//abc/a.mp4", "abc/a.mp4"] {
            assert_eq!(parse(&get(path), "abc"), Err("404 Not Found"), "{path}");
        }
        assert!(parse("POST /abc/a HTTP/1.1\r\n\r\n", "abc").is_err());
        assert!(parse("", "abc").is_err());
    }

    #[test]
    fn ranges_stay_in_the_file() {
        assert_eq!(range("0-99", 1000), Some(0..100));
        assert_eq!(range("900-", 1000), Some(900..1000));
        assert_eq!(range("900-5000", 1000), Some(900..1000));
        assert_eq!(range("-100", 1000), Some(900..1000));
        assert_eq!(range("-5000", 1000), Some(0..1000));
        assert_eq!(range(&format!("0-{}", u64::MAX), 1000), Some(0..1000));
        for asked in ["1000-", "5-4", "-0", "-", "a-b", "5"] {
            assert_eq!(range(asked, 1000), None, "{asked}");
        }
        assert_eq!(range("0-", 0), None);
    }

    #[test]
    fn names_are_escaped() {
        assert_eq!(escape("a b/é?.mp4"), "a%20b%2F%C3%A9%3F.mp4");
    }

    #[tokio::test]
    #[ignore = "needs a running daemon"]
    async fn serves_files_by_parts() {
        let dir = deskconn_daemon::config_dir().unwrap();
        let machine = deskconn_daemon::machines(&dir).unwrap().remove(0);
        let path = std::env::temp_dir().join(format!("deskconn-files-play-{}.mp4", std::process::id()));
        // More than comes at a time.
        let data: Vec<u8> = (0..2_500_000).map(|n| (n % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let entry: Entry = serde_json::from_value(serde_json::json!({
            "name": "a.mp4", "path": path.to_str().unwrap(), "size": data.len(),
        }))
        .unwrap();
        let address = serve(&dir, &machine, entry).await.unwrap();
        let (host, target) = address.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let ask = async |request: String| {
            let mut stream = TcpStream::connect(host).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut reply = Vec::new();
            stream.read_to_end(&mut reply).await.unwrap();
            let head = reply.windows(4).position(|end| end == b"\r\n\r\n").unwrap() + 4;
            let body = reply.split_off(head);
            (String::from_utf8(reply).unwrap(), body)
        };
        let (head, body) = ask(format!("GET /{target} HTTP/1.1\r\n\r\n")).await;
        assert!(head.starts_with("HTTP/1.1 200") && body == data, "{head}");
        let (head, body) = ask(format!("GET /{target} HTTP/1.1\r\nRange: bytes=7-1500006\r\n\r\n")).await;
        assert!(head.contains("Content-Range: bytes 7-1500006/2500000"), "{head}");
        assert!(body == data[7..1_500_007]);
        let (head, body) = ask(format!("HEAD /{target} HTTP/1.1\r\n\r\n")).await;
        assert!(head.contains("Content-Length: 2500000") && body.is_empty(), "{head}");
        let (head, body) = ask("GET /a.mp4 HTTP/1.1\r\n\r\n".to_owned()).await;
        assert!(head.starts_with("HTTP/1.1 404") && body.is_empty(), "{head}");
        std::fs::remove_file(&path).unwrap();
    }
}
