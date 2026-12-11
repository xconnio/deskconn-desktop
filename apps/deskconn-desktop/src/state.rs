//! How the window was left, kept for the next run in `state.json` in the app's configuration
//! directory (`~/.config/deskconn-desktop` on Linux).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// Whether the sidebar shows only the apps' icons.
    pub sidebar_collapsed: bool,
    /// Whether the sidebar is hidden, for the one app shown to have the window. It comes back
    /// collapsed or not, as it was.
    pub sidebar_hidden: bool,
    /// The app last shown, by its id, to show again; empty for the first.
    pub app: String,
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
    Some(dirs::config_dir()?.join("deskconn-desktop").join("state.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_are_the_defaults() {
        let state: State = serde_json::from_str("{}").unwrap();
        assert_eq!(state, State::default());
        // As the versions before the sidebar could be hidden saved it.
        let state: State = serde_json::from_str(r#"{"sidebar_collapsed": true}"#).unwrap();
        assert!(state.sidebar_collapsed);
        assert!(!state.sidebar_hidden);
    }
}
