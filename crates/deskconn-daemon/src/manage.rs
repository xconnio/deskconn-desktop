//! Managing the account's machines: listing, updating and detaching them, which the local daemon
//! does, this machine's by itself and the others' through it.

use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use xconn::Value;

use crate::account::{NO_SUCH_PROCEDURE, decode};
use crate::{Daemon, Machine, describe};

const MACHINE_REFRESH: &str = "local.deskconn.machine.refresh";
const MACHINE_DETACH: &str = "local.deskconn.machine.detach";
const UPDATE: &str = "local.deskconn.update";
const UPDATE_STATUS: &str = "local.deskconn.update.status";
const UPDATE_LATEST: &str = "local.deskconn.update.latest";
const TERMINAL_OPEN: &str = "local.deskconn.terminal.open";
const PROXY_PING: &str = "local.deskconn.proxy.ping";

/// What a machine itself serves; only its owner may call the update.
const MACHINE_VERSION: &str = "com.deskconn.machine.version";
const MACHINE_UPDATE: &str = "com.deskconn.admin.machine.update";

/// The errors for a machine that isn't connected: the router's, and the daemon's for one that
/// left moments ago, whose realm the router still keeps open.
const OFFLINE: [&str; 2] = ["io.xconn.error.resource_offline", "the machine is offline"];

/// The version a machine runs, and its update.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Version {
    pub version: String,
    /// Whether its daemon can update itself.
    #[serde(default)]
    pub can_update: bool,
    /// The update under way, or the last one if it failed.
    #[serde(default)]
    pub update: Option<Update>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Update {
    pub state: UpdateState,
    /// The version it's to.
    #[serde(default)]
    pub version: String,
    /// Why it failed.
    #[serde(default)]
    pub error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateState {
    Updating,
    Restarting,
    Failed,
}

/// How a machine answers when asked its version.
#[derive(Debug, Clone, PartialEq)]
pub enum Presence {
    Offline,
    /// Online, but too old to say its version or update itself. This machine's is known all the
    /// same.
    TooOld(Option<String>),
    Online(Version),
}

/// Whether two versions are the same: releases are tagged with a v before what the daemon says.
pub fn same_version(a: &str, b: &str) -> bool {
    a.trim_start_matches('v') == b.trim_start_matches('v')
}

/// Why a call of the local daemon's failed.
enum Failure {
    /// The daemon is too old to have the procedure.
    Missing,
    Other(anyhow::Error),
}

impl Failure {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Missing => anyhow!("this machine's deskconn is too old for this: run `desk self update` here"),
            Self::Other(err) => err,
        }
    }
}

impl Daemon {
    /// Has the daemon list the account's machines afresh and save them, for `machines` to read.
    pub async fn refresh_machines(&self) -> Result<()> {
        self.local(MACHINE_REFRESH, None)
            .await
            .map(drop)
            .map_err(Failure::into_error)
    }

    /// Removes machine from the account, whether it's online or not.
    pub async fn detach(&self, machine: &Machine) -> Result<()> {
        self.local(MACHINE_DETACH, Some(machine.authid.as_str()))
            .await
            .map(drop)
            .map_err(Failure::into_error)
    }

    /// Sends path, a rooted one here, to the device showing this machine's terminal session, to be
    /// opened there, as `desk open` does.
    pub async fn open_on_device(&self, session: &str, path: &str) -> Result<()> {
        self.local(TERMINAL_OPEN, [session, path])
            .await
            .map(drop)
            .map_err(Failure::into_error)
    }

    /// The latest release's version.
    pub async fn latest_version(&self) -> Result<String> {
        match self
            .local(UPDATE_LATEST, None)
            .await
            .map_err(Failure::into_error)?
            .first()
        {
            Some(Value::Str(version)) => Ok(version.clone()),
            _ => bail!("the daemon returned no version"),
        }
    }

    /// Asks machine its version and how its update is going.
    pub async fn presence(&self, machine: &Machine) -> Result<Presence> {
        if machine.local {
            return match self.local(UPDATE_STATUS, None).await {
                Ok(args) => Ok(Presence::Online(decode(args.first(), "check the version")?)),
                Err(Failure::Missing) => Ok(Presence::TooOld(self.version().await.ok())),
                Err(Failure::Other(err)) => Err(err),
            };
        }
        match self.call(&machine.realm, MACHINE_VERSION, b"{}").await {
            Ok(data) => Ok(Presence::Online(serde_json::from_slice(&data)?)),
            Err(err) => match absence(&err.to_string()) {
                Some(Absence::Offline) => Ok(Presence::Offline),
                // A machine that went offline has no procedures either: one online answers a ping.
                Some(Absence::NoProcedure) => match self.local(PROXY_PING, Some(machine.realm.as_str())).await {
                    Ok(_) => Ok(Presence::TooOld(None)),
                    Err(Failure::Missing) => Ok(Presence::Offline),
                    Err(Failure::Other(err)) if absence(&err.to_string()).is_some() => Ok(Presence::Offline),
                    Err(Failure::Other(err)) => Err(err),
                },
                None => Err(err),
            },
        }
    }

    /// Starts updating machine to the latest release, without waiting for it: `presence` says how
    /// it goes. The version returned has no update if there's nothing newer.
    pub async fn update(&self, machine: &Machine) -> Result<Version> {
        if machine.local {
            let args = self.local(UPDATE, None).await.map_err(Failure::into_error)?;
            return decode(args.first(), "update");
        }
        let data = self.call(&machine.realm, MACHINE_UPDATE, b"{}").await?;
        Ok(serde_json::from_slice(&data)?)
    }

    /// Calls a procedure of the local daemon's own, returning its result's args.
    async fn local<'a>(&self, procedure: &str, args: impl IntoIterator<Item = &'a str>) -> Result<Vec<Value>, Failure> {
        let mut call = self.session.call(procedure);
        for arg in args {
            call = call.arg(arg);
        }
        let result = match call.await {
            Ok(result) => result,
            Err(e) => {
                return Err(match e.application {
                    Some(error) if error.uri == NO_SUCH_PROCEDURE => Failure::Missing,
                    _ => Failure::Other(anyhow!("{}", e.message)),
                });
            }
        };
        match result.error {
            Some(error) if error.uri == NO_SUCH_PROCEDURE => Err(Failure::Missing),
            Some(error) => Err(Failure::Other(anyhow!(
                "{}",
                describe(&error.uri, error.args.as_deref())
            ))),
            None => Ok(result.args.unwrap_or_default()),
        }
    }
}

/// What a failed call through the daemon says of the machine, which it only says in words.
#[derive(Debug, PartialEq)]
enum Absence {
    Offline,
    NoProcedure,
}

fn absence(error: &str) -> Option<Absence> {
    if OFFLINE.iter().any(|offline| error.contains(offline)) {
        Some(Absence::Offline)
    } else if error.contains(NO_SUCH_PROCEDURE) {
        Some(Absence::NoProcedure)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_version_with_and_without_an_update() {
        let idle: Version = serde_json::from_str(r#"{"version":"0.1.0","can_update":true}"#).unwrap();
        assert_eq!(idle.update, None);
        assert!(idle.can_update);
        let failed: Version = serde_json::from_str(
            r#"{"version":"0.1.0","can_update":true,
                "update":{"state":"failed","version":"v0.2.0","error":"disk full"}}"#,
        )
        .unwrap();
        let update = failed.update.unwrap();
        assert_eq!(update.state, UpdateState::Failed);
        assert_eq!(update.error, "disk full");
    }

    #[test]
    fn compares_versions_as_releases_are_tagged() {
        assert!(same_version("0.1.0-beta.88d1346", "v0.1.0-beta.88d1346"));
        assert!(!same_version("0.1.0-beta.25a4b21", "v0.1.0-beta.88d1346"));
    }

    #[test]
    fn tells_offline_from_too_old() {
        assert_eq!(absence("the machine is offline"), Some(Absence::Offline));
        assert_eq!(
            absence("xconn: failed to join: MyError: io.xconn.error.resource_offline"),
            Some(Absence::Offline)
        );
        assert_eq!(
            absence("wamp.error.no_such_procedure: no callee"),
            Some(Absence::NoProcedure)
        );
        assert_eq!(absence("timed out"), None);
    }

    /// Against the daemon running here, which serves updates: `make test-daemon`.
    #[tokio::test]
    #[ignore]
    async fn asks_the_daemon() {
        let dir = crate::config_dir().unwrap();
        let daemon = Daemon::connect(&dir).await.unwrap();
        let this = crate::machines(&dir).unwrap().remove(0);
        let Presence::Online(version) = daemon.presence(&this).await.unwrap() else {
            panic!("this machine is online");
        };
        assert!(same_version(&version.version, &daemon.version().await.unwrap()));
        assert!(!daemon.latest_version().await.unwrap().is_empty());
    }
}
