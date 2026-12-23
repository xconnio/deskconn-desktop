//! Signing this machine's user in and out of their account, which the daemon does: it keeps the
//! login's key, the CLI's own, so one login is both the CLI's and the apps'.

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use xconn::Value;
use xconn::call::Call;
use xconn::session::Session;

pub use crate::{Daemon, config_dir};
use crate::{Machine, describe};

const LOGIN: &str = "local.deskconn.login";
const LOGIN_CANCEL: &str = "local.deskconn.login.cancel";
const LOGIN_STATUS: &str = "local.deskconn.login.status";
const LOGOUT: &str = "local.deskconn.logout";
const VERSION: &str = "local.deskconn.version";

/// The error a daemon without a procedure answers with: one too old for what's asked of it.
pub(crate) const NO_SUCH_PROCEDURE: &str = "wamp.error.no_such_procedure";

/// What a daemon too old to sign in says it is.
const TOO_OLD: &str = "the deskconn daemon is too old to sign in from here: update deskconn, or use `desk auth login`";

/// Whether someone is signed in, and as whom.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Status {
    #[serde(default)]
    pub signed_in: bool,
    #[serde(default)]
    pub authid: String,
    #[serde(default)]
    pub name: String,
    /// Signed out because the login's key expired.
    #[serde(default)]
    pub expired: bool,
}

impl Status {
    /// The name the user goes by: their display name, or else their authid.
    pub fn label(&self) -> &str {
        if self.name.is_empty() { &self.authid } else { &self.name }
    }
}

/// The account signed in to, and its machines.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Account {
    pub authid: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub machines: Vec<Machine>,
}

/// Where to approve a login, and the code to check there.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LoginPrompt {
    pub url: String,
    pub code: String,
}

/// A login under way: the daemon waits for it to be approved in a browser. Dropping it gives it up.
pub struct Login {
    call: Call,
    session: Session,
}

impl Daemon {
    /// The daemon's version, e.g. `v0.1.0-beta`; it fails for a daemon too old to sign in.
    pub async fn version(&self) -> Result<String> {
        let args = self.call_once(VERSION, "check the daemon's version").await?;
        match args.first() {
            Some(Value::Str(version)) => Ok(version.clone()),
            _ => bail!("check the daemon's version: the daemon returned none"),
        }
    }

    /// Whether someone is signed in, and as whom.
    pub async fn status(&self) -> Result<Status> {
        let args = self.call_once(LOGIN_STATUS, "check who is signed in").await?;
        decode(args.first(), "check who is signed in")
    }

    /// Signs out: the daemon revokes the login's key and removes it.
    pub async fn logout(&self) -> Result<()> {
        self.call_once(LOGOUT, "sign out").await.map(drop)
    }

    /// Gives up the login under way, from this app or another, returning whether there was one.
    pub async fn cancel_login(&self) -> Result<bool> {
        let args = self.call_once(LOGIN_CANCEL, "cancel the login").await?;
        Ok(matches!(args.first(), Some(Value::Bool(true))))
    }

    /// Starts a login: `Login::prompt` says where to approve it, and `Login::finish` waits for it.
    pub async fn login(&self) -> Result<Login> {
        let call = self
            .session
            .call(LOGIN)
            .stream()
            .await
            .map_err(|e| anyhow!("sign in: {}", e.message))?;
        Ok(Login {
            call,
            session: self.session.clone(),
        })
    }

    /// Calls procedure, which takes nothing, returning its result's args.
    async fn call_once(&self, procedure: &str, action: &str) -> Result<Vec<Value>> {
        let result = self
            .session
            .call(procedure)
            .await
            .map_err(|e| anyhow!("{action}: {}", e.message))?;
        if let Some(error) = result.error {
            if error.uri == NO_SUCH_PROCEDURE {
                bail!(TOO_OLD);
            }
            bail!("{action}: {}", describe(&error.uri, error.args.as_deref()));
        }
        Ok(result.args.unwrap_or_default())
    }
}

impl Login {
    /// Waits for where to approve the login.
    pub async fn prompt(&self) -> Result<LoginPrompt> {
        let result = self.receive().await?;
        if !result.is_progress() {
            bail!("sign in: the daemon didn't say where to approve the login");
        }
        decode(result.args.as_deref().and_then(<[Value]>::first), "sign in")
    }

    /// Waits for the login to be approved, returning the account signed in to.
    pub async fn finish(&self) -> Result<Account> {
        loop {
            let result = self.receive().await?;
            if !result.is_progress() {
                return decode(result.args.as_deref().and_then(<[Value]>::first), "sign in");
            }
        }
    }

    /// Gives the login up, telling the daemon outright as well as cancelling the call.
    pub async fn cancel(&self) {
        self.call.cancel();
        let _ = self.session.call(LOGIN_CANCEL).await;
    }

    async fn receive(&self) -> Result<xconn::Result> {
        match self.call.receive().await {
            Ok(Some(result)) => Ok(result),
            Ok(None) => bail!("sign in: the daemon ended the login without an answer"),
            Err(e) => match e.application {
                Some(error) if error.uri == NO_SUCH_PROCEDURE => bail!(TOO_OLD),
                Some(error) => bail!("{}", describe(&error.uri, error.args.as_deref())),
                None => bail!("sign in: {}", e.message),
            },
        }
    }
}

/// value, a dict, as T.
pub(crate) fn decode<T: for<'de> Deserialize<'de>>(value: Option<&Value>, action: &str) -> Result<T> {
    let value = value.with_context(|| format!("{action}: the daemon returned nothing"))?;
    serde_json::from_value(to_json(value)).with_context(|| format!("{action}: unexpected answer from the daemon"))
}

/// value as JSON, to deserialize.
fn to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Int(n) => (*n).into(),
        Value::UInt(n) => (*n).into(),
        Value::Float(n) => (*n).into(),
        Value::Bool(b) => (*b).into(),
        Value::Str(s) => s.clone().into(),
        Value::List(items) => items.iter().map(to_json).collect(),
        Value::Dict(dict) => dict
            .iter()
            .map(|(key, value)| (key.clone(), to_json(value)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        Value::Bytes(bytes) => bytes.to_vec().into(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn dict(entries: &[(&str, Value)]) -> Value {
        Value::Dict(
            entries
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect::<HashMap<_, _>>(),
        )
    }

    #[test]
    fn decodes_the_status() {
        let signed_in = dict(&[
            ("signed_in", Value::Bool(true)),
            ("authid", Value::Str("me@example.com".into())),
            ("name", Value::Str("Me".into())),
        ]);
        let status: Status = decode(Some(&signed_in), "status").unwrap();
        assert!(status.signed_in);
        assert_eq!(status.label(), "Me");

        let expired = dict(&[("signed_in", Value::Bool(false)), ("expired", Value::Bool(true))]);
        let status: Status = decode(Some(&expired), "status").unwrap();
        assert!(!status.signed_in && status.expired);
    }

    #[test]
    fn decodes_the_account_and_its_machines() {
        let machine = dict(&[
            ("authid", Value::Str("machine-1".into())),
            ("id", Value::Str("1".into())),
            ("name", Value::Str("office".into())),
            ("realm", Value::Str("realm-1".into())),
            ("organization", dict(&[])),
        ]);
        let account = dict(&[
            ("authid", Value::Str("me@example.com".into())),
            ("name", Value::Str("Me".into())),
            ("machines", Value::List(vec![machine])),
        ]);
        let account: Account = decode(Some(&account), "sign in").unwrap();
        assert_eq!(account.machines.len(), 1);
        assert_eq!(account.machines[0].label(), "office");
    }

    #[test]
    fn decodes_the_prompt() {
        let prompt = dict(&[
            ("url", Value::Str("https://example.com/login".into())),
            ("code", Value::Str("ABCD-EFGH".into())),
        ]);
        let prompt: LoginPrompt = decode(Some(&prompt), "sign in").unwrap();
        assert_eq!(prompt.code, "ABCD-EFGH");
    }

    /// Against the daemon running here, which serves sign-in: `make test-daemon`.
    #[tokio::test]
    #[ignore]
    async fn asks_the_daemon() {
        let daemon = Daemon::connect(&config_dir().unwrap()).await.unwrap();
        assert!(daemon.version().await.unwrap().starts_with('v'));
        let status = daemon.status().await.unwrap();
        assert_eq!(status.signed_in, !status.authid.is_empty());
        assert!(!daemon.cancel_login().await.unwrap(), "no login to cancel");
    }
}
