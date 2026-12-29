//! What the editor keeps for the next run, in `state.json` in its configuration directory
//! (`~/.config/deskconn-editor` on Linux): the machine, its folder, and the files that were open.

use std::collections::BTreeMap;
use std::path::PathBuf;

use deskconn_daemon::{Machine, THIS_MACHINE_REALM};
use serde::{Deserialize, Serialize};

/// What a machine is kept by: its realm, but for this machine, whose own changes as it's attached to
/// an account and detached.
pub fn key(machine: &Machine) -> &str {
    if machine.local {
        THIS_MACHINE_REALM
    } else {
        &machine.realm
    }
}

/// The machine that's kept by a key, or that has it for a realm, by its place among machines.
pub fn find(machines: &[Machine], kept: &str) -> Option<usize> {
    machines
        .iter()
        .position(|machine| key(machine) == kept || machine.realm == kept)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenFile {
    /// The machine's realm, or what stands for it: see key.
    pub realm: String,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pane {
    pub files: Vec<OpenFile>,
    /// The file shown, by its place among them.
    pub active: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The machine picked, by its key.
    pub realm: String,
    /// The folder open on each machine, by its key.
    pub folders: BTreeMap<String, String>,
    pub panes: Vec<Pane>,
    /// Whether the panes are one above the other, rather than side by side.
    pub stacked: bool,
    /// The tree's width, in pixels at the usual zoom, as it was dragged to.
    pub tree_width: Option<f32>,
}

impl State {
    /// The saved state, or the default if there's none or it can't be read.
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(data) => serde_json::from_str(&data).unwrap_or_else(|err| {
                eprintln!("ignoring {}: {err}", path.display());
                Self::default()
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(err) => {
                eprintln!("read {}: {err}", path.display());
                Self::default()
            }
        }
    }

    /// Saves the state, replacing the file whole so that it's never left half written. Failing
    /// is only said, as the state is only a convenience.
    pub fn save(&self) {
        let Some(path) = path() else {
            return;
        };
        let dir = path.parent().expect("the state file is in a directory");
        // A name of this process's own, as another copy of the app may be saving too.
        let temporary = dir.join(format!(".state.json.{}.tmp", std::process::id()));
        let saved = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&temporary, serde_json::to_string_pretty(self)? + "\n"))
            .and_then(|()| std::fs::rename(&temporary, &path));
        if let Err(err) = saved {
            let _ = std::fs::remove_file(&temporary);
            eprintln!("save {}: {err}", path.display());
        }
    }
}

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("deskconn-editor").join("state.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_machine_is_the_same_one_attached_or_not() {
        let machine = |realm: &str, local| Machine {
            name: String::new(),
            authid: String::new(),
            realm: realm.to_owned(),
            alias: String::new(),
            role: String::new(),
            local,
        };
        let attached = [machine("mine", true), machine("other", false)];
        let detached = [machine(THIS_MACHINE_REALM, true)];
        assert_eq!(key(&attached[0]), key(&detached[0]));
        assert_eq!(find(&attached, key(&detached[0])), Some(0));
        assert_eq!(find(&detached, key(&attached[0])), Some(0));
        assert_eq!(find(&attached, "mine"), Some(0));
        assert_eq!(find(&attached, key(&attached[1])), Some(1));
        assert_eq!(find(&detached, "other"), None);
    }

    #[test]
    fn missing_fields_are_the_defaults() {
        let state: State = serde_json::from_str("{}").unwrap();
        assert_eq!(state, State::default());
        let state: State = serde_json::from_str(r#"{"panes": [{}]}"#).unwrap();
        assert_eq!(state.panes, [Pane::default()]);
    }
}
