//! The local deskconn daemon (`desk serve`), and the machines the CLI knows about.
//!
//! The daemon serves the CLI's realm on `~/.deskconn/deskconn.sock`. Its stream proxy opens a
//! feature's stream to a machine on the daemon's persistent connection to it, and its file
//! proxy makes a call to a machine for us, end-to-end encrypted on the way.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use xconn::Value;
use xconn::client::connect_anonymous;
pub use xconn::rawsocket::BoxStream;
use xconn::session::Session;

pub mod account;
pub mod manage;

const LOCAL_REALM: &str = "local.deskconn";
const PROXY_STREAM: &str = "local.deskconn.proxy.stream";
/// Calls a procedure of a machine with a JSON request, for its JSON result.
const PROXY_FILE_OP: &str = "local.deskconn.proxy.file.op";
/// Reads a file of a machine, in chunks.
const PROXY_FILE_CAT: &str = "local.deskconn.proxy.file.cat";
const TERMINAL_STREAM: &str = "com.deskconn.terminal.stream";
/// How long a call whose stream ended has to say why.
const CALL_ERROR_TIMEOUT: Duration = Duration::from_secs(1);

/// The runtime the apps' connections run on.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("start the async runtime")
    });
    &RUNTIME
}

/// A machine of the signed-in account.
#[derive(Debug, Clone, Deserialize)]
pub struct Machine {
    pub authid: String,
    pub name: String,
    pub realm: String,
    #[serde(default)]
    pub alias: String,
    /// The signed-in user's role on it: owner, admin or member. Empty if the daemon that listed
    /// it didn't say.
    #[serde(default)]
    pub role: String,
    /// Whether this realm belongs to the machine running the local daemon.
    #[serde(skip)]
    pub local: bool,
}

impl Machine {
    /// The name the user knows the machine by.
    pub fn label(&self) -> &str {
        if self.alias.is_empty() { &self.name } else { &self.alias }
    }
}

/// The CLI's configuration directory. A snap has a home of its own, so there it's in the user's
/// real home.
pub fn config_dir() -> Result<PathBuf> {
    let home = std::env::var_os("SNAP_REAL_HOME")
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .context("no home directory")?;
    Ok(home.join(".deskconn"))
}

/// The realm the daemon serves this machine itself by, attached or not, signed in or not: in
/// process, with no connection out. Only streams are opened on it, not calls.
pub const THIS_MACHINE_REALM: &str = "this-machine.deskconn";
/// What this machine is called when even its hostname can't be read.
const THIS_MACHINE_LABEL: &str = "This machine";

/// What this machine is called while the account's machines aren't listed: user@host, as a
/// shell's prompt shows it.
fn this_machine_label() -> String {
    prompt_label(
        std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).ok(),
        hostname(),
    )
}

/// user@host, host only up to its first dot, as a shell's prompt shows it; whatever of it there
/// is.
fn prompt_label(user: Option<String>, host: Option<String>) -> String {
    let user = user.filter(|user| !user.is_empty());
    let host = host
        .as_deref()
        .map(|host| host.trim().split('.').next().unwrap_or_default().to_owned())
        .filter(|host| !host.is_empty());
    match (user, host) {
        (Some(user), Some(host)) => format!("{user}@{host}"),
        (None, Some(host)) => host,
        _ => THIS_MACHINE_LABEL.to_owned(),
    }
}

/// This machine's hostname. Linux has it in /proc, which a snap can read too.
#[cfg(target_os = "linux")]
fn hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
}

/// This machine's hostname, as the system's hostname command says.
#[cfg(not(target_os = "linux"))]
fn hostname() -> Option<String> {
    let output = std::process::Command::new("hostname").output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The machines the CLI lists, as `desk ls` last saved them, with this machine first: it's
/// always there, as the daemon serves it without the account.
pub fn machines(dir: &Path) -> Result<Vec<Machine>> {
    #[derive(Deserialize)]
    struct Config {
        #[serde(default)]
        machines: Vec<Machine>,
    }
    #[derive(Deserialize)]
    struct Credentials {
        authid: String,
        realm: String,
    }

    let path = dir.join("config.yml");
    // None yet, until `desk ls` lists them.
    let mut machines: Vec<Machine> = match std::fs::read_to_string(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        data => {
            let data = data.with_context(|| format!("read {}", path.display()))?;
            let config: Config = serde_yaml_ng::from_str(&data).with_context(|| format!("read {}", path.display()))?;
            config.machines.into_iter().filter(|m| !m.realm.is_empty()).collect()
        }
    };
    // This machine's own credentials, if it's attached.
    let own = std::fs::read_to_string(dir.join("credentials.json"))
        .ok()
        .and_then(|data| serde_json::from_str::<Credentials>(&data).ok())
        .filter(|own| !own.realm.is_empty());
    let this = match &own {
        Some(own) => match machines.iter().position(|m| m.authid == own.authid) {
            Some(i) => machines.remove(i),
            // Signed out, the account's machines aren't listed: it's still this one.
            None => Machine {
                name: this_machine_label(),
                authid: own.authid.clone(),
                realm: own.realm.clone(),
                alias: String::new(),
                role: String::new(),
                local: false,
            },
        },
        None => Machine {
            authid: String::new(),
            name: this_machine_label(),
            realm: THIS_MACHINE_REALM.to_owned(),
            alias: String::new(),
            role: String::new(),
            local: false,
        },
    };
    machines.insert(0, this);
    for machine in &mut machines {
        machine.local =
            machine.realm == THIS_MACHINE_REALM || own.as_ref().is_some_and(|own| machine.realm == own.realm);
    }
    Ok(machines)
}

/// A connection to the local daemon.
pub struct Daemon {
    pub(crate) session: Session,
}

impl Daemon {
    pub async fn connect(dir: &Path) -> Result<Self> {
        let socket = dir.join("deskconn.sock");
        let session = connect_anonymous(&format!("unix+yamux://{}", socket.display()), LOCAL_REALM)
            .await
            .map_err(|e| {
                anyhow!(
                    "connect to the deskconn daemon (is `desk serve` running?): {}",
                    e.message
                )
            })?;
        Ok(Self { session })
    }

    /// Reports whether the daemon's connection to the machine of realm takes a direct path,
    /// rather than the Hub.
    pub async fn direct(&self, realm: &str) -> Result<bool> {
        let result = self
            .session
            .call(PROXY_STREAM)
            .arg(realm)
            .arg("")
            .await
            .map_err(|e| anyhow!("check the path to the machine: {}", e.message))?;
        if let Some(error) = result.error {
            bail!(
                "check the path to the machine: {}",
                describe(&error.uri, error.args.as_deref())
            );
        }
        Ok(matches!(result.args.as_deref(), Some([Value::Bool(true), ..])))
    }

    /// Opens a stream to the persistent terminal sessions of the machine of realm.
    pub async fn open_terminal(&self, realm: &str) -> Result<BoxStream> {
        self.open_stream(realm, TERMINAL_STREAM)
            .await
            .map_err(|e| anyhow!("open terminal: {e}"))
    }

    /// Opens a stream to procedure, one that gives its caller a stream, on the machine of realm.
    pub async fn open_stream(&self, realm: &str, procedure: &str) -> Result<BoxStream> {
        let result = self
            .session
            .call(PROXY_STREAM)
            .arg(realm)
            .arg(procedure)
            .await
            .map_err(|e| anyhow!("{}", e.message))?;
        if let Some(error) = result.error {
            bail!("{}", describe(&error.uri, error.args.as_deref()));
        }
        let reference = result
            .args
            .as_ref()
            .and_then(|args| args.get(1))
            .context("the daemon returned no stream")?;
        self.session
            .open_stream_argument(reference)
            .await
            .map_err(|e| anyhow!("open a stream: {}", e.message))
    }
}

impl Daemon {
    /// Calls procedure on the machine of realm with request, as JSON, for its result, as JSON.
    /// The daemon encrypts the request and decrypts the result.
    pub async fn call(&self, realm: &str, procedure: &str, request: &[u8]) -> Result<Vec<u8>> {
        let result = self
            .session
            .call(PROXY_FILE_OP)
            .arg(realm)
            .arg(procedure)
            .arg(request)
            .await
            .map_err(|e| anyhow!("{}", e.message))?;
        if let Some(error) = result.error {
            bail!("{}", describe(&error.uri, error.args.as_deref()));
        }
        match result.args.as_deref() {
            Some([value, ..]) => bytes(value).context("the daemon returned no result"),
            _ => bail!("the daemon returned no result"),
        }
    }

    /// Reads the file at path on the machine of realm, whole.
    pub async fn read_file(&self, realm: &str, path: &str) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.read_file_chunks(realm, path, |chunk| {
            data.extend(chunk);
            Ok(())
        })
        .await?;
        Ok(data)
    }

    /// Reads the file at path on the machine of realm, giving read each chunk of it as it comes.
    pub async fn read_file_chunks(
        &self,
        realm: &str,
        path: &str,
        mut read: impl FnMut(Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let call = self
            .session
            .call(PROXY_FILE_CAT)
            .arg(realm)
            .arg(path)
            .stream()
            .await
            .map_err(|e| anyhow!("{}", e.message))?;
        while let Some(result) = call.receive().await.map_err(|e| anyhow!("{}", e.message))? {
            if let Some(error) = result.error {
                bail!("{}", describe(&error.uri, error.args.as_deref()));
            }
            // Each chunk comes as a progressive result, and the last result has none.
            if result.details.get("progress") == Some(&Value::Bool(true))
                && let Some([chunk, ..]) = result.args.as_deref()
            {
                read(bytes(chunk).context("the daemon returned a chunk that isn't bytes")?)?;
            }
        }
        Ok(())
    }

    /// Runs work on a stream to procedure, one that takes its stream from the caller, on the
    /// machine of realm. The call lasts as long as the stream.
    pub async fn with_stream<T, F: Future<Output = Result<T>>>(
        &self,
        realm: &str,
        procedure: &str,
        work: impl FnOnce(BoxStream) -> F,
    ) -> Result<T> {
        let (reference, stream) = self
            .session
            .offer_stream()
            .await
            .map_err(|e| anyhow!("open a stream: {}", e.message))?;
        let call = async {
            let result = self
                .session
                .call(PROXY_STREAM)
                .arg(realm)
                .arg(procedure)
                .arg(Value::Null)
                .arg(reference)
                .await
                .map_err(|e| anyhow!("{}", e.message))?;
            match result.error {
                Some(error) => bail!("{}", describe(&error.uri, error.args.as_deref())),
                None => Ok(()),
            }
        };
        let work = work(stream);
        tokio::pin!(call, work);
        tokio::select! {
            called = &mut call => {
                called?;
                work.await
            }
            worked = &mut work => match worked {
                // The stream ends as the call fails: the call says why.
                Err(err) => match tokio::time::timeout(CALL_ERROR_TIMEOUT, call).await {
                    Ok(Err(why)) => Err(why),
                    _ => Err(err),
                },
                worked => worked,
            },
        }
    }
}

/// A value's bytes, if it has them.
fn bytes(value: &Value) -> Option<Vec<u8>> {
    match value {
        Value::Bytes(bytes) => Some(bytes.0.clone()),
        Value::Str(text) => Some(text.clone().into_bytes()),
        _ => None,
    }
}

/// An error's message when it has one, else its URI.
pub(crate) fn describe(uri: &str, args: Option<&[Value]>) -> String {
    match args.and_then(|args| args.first()) {
        Some(Value::Str(message)) => message.clone(),
        _ => uri.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_the_message_without_its_uri() {
        let args = vec![Value::Str("the machine is offline".to_owned())];
        assert_eq!(
            describe("wamp.error.operation_failed", Some(&args)),
            "the machine is offline"
        );
    }

    #[test]
    fn describes_the_uri_without_a_message() {
        assert_eq!(
            describe("wamp.error.operation_failed", None),
            "wamp.error.operation_failed"
        );
    }

    /// A config directory of its own, removed after.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("deskconn-daemon-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, file: &str, data: &str) {
            std::fs::write(self.0.join(file), data).unwrap();
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn realms(machines: &[Machine]) -> Vec<&str> {
        machines.iter().map(|m| m.realm.as_str()).collect()
    }

    #[test]
    fn this_machine_without_anything() {
        let dir = Dir::new("bare");
        let machines = machines(&dir.0).unwrap();
        assert_eq!(realms(&machines), [THIS_MACHINE_REALM]);
        assert_eq!(machines[0].label(), this_machine_label());
        assert!(machines[0].local);
    }

    #[test]
    fn labels_this_machine_as_a_prompt_does() {
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            prompt_label(some("muzzammil"), some("office-pc\n")),
            "muzzammil@office-pc"
        );
        assert_eq!(prompt_label(some("me"), some("mac.local")), "me@mac");
        assert_eq!(prompt_label(None, some("office-pc")), "office-pc");
        assert_eq!(prompt_label(some("me"), None), THIS_MACHINE_LABEL);
        assert_eq!(prompt_label(some(""), some("")), THIS_MACHINE_LABEL);
    }

    #[test]
    fn this_machine_attached_signed_out() {
        let dir = Dir::new("signed-out");
        dir.write("config.yml", "machines: []\n");
        dir.write("credentials.json", r#"{"realm":"realm-1","authid":"machine-1"}"#);
        let machines = machines(&dir.0).unwrap();
        assert_eq!(realms(&machines), ["realm-1"]);
        assert_eq!(machines[0].label(), this_machine_label());
        assert!(machines[0].local);
    }

    #[test]
    fn this_machine_first_of_the_account() {
        let dir = Dir::new("signed-in");
        dir.write(
            "config.yml",
            "machines:\n  - {authid: machine-2, name: fedora, realm: realm-2}\n  \
             - {authid: machine-1, name: office-pc, realm: realm-1, alias: office}\n",
        );
        dir.write("credentials.json", r#"{"realm":"realm-1","authid":"machine-1"}"#);
        let machines = machines(&dir.0).unwrap();
        assert_eq!(realms(&machines), ["realm-1", "realm-2"]);
        assert_eq!(machines[0].label(), "office");
        assert!(machines[0].local);
        assert!(!machines[1].local);
    }
}
