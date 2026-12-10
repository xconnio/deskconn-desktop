//! What the review keeps for the next run, in `state.json` in its configuration directory
//! (`~/.config/deskconn-review` on Linux): the repositories reviewed last, and the noise hidden.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::noise::Noise;

/// How many repositories are remembered.
const RECENT: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    /// The machine's realm.
    pub realm: String,
    /// The repository's path on it, as it was typed.
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The repositories reviewed, the last first.
    pub recent: Vec<Repo>,
    pub hidden: Vec<Noise>,
    /// The list of commits' height, in pixels at the usual zoom, as it was dragged to.
    pub commits_height: Option<f32>,
    /// The terminal's height, in pixels at the usual zoom, as it was dragged to.
    pub terminal_height: Option<f32>,
    /// Whether a commit's description is shown over its changes, or only its subject.
    pub show_description: bool,
    /// The list of commits and files' width, in pixels at the usual zoom, as it was dragged to.
    pub files_width: Option<f32>,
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

    /// Puts repo first among the recent ones.
    pub fn reviewed(&mut self, repo: Repo) {
        self.recent.retain(|recent| *recent != repo);
        self.recent.insert(0, repo);
        self.recent.truncate(RECENT);
    }
}

fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("deskconn-review").join("state.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(path: &str) -> Repo {
        Repo {
            realm: "realm-1".into(),
            path: path.into(),
        }
    }

    #[test]
    fn the_last_reviewed_comes_first_once() {
        let mut state = State::default();
        state.reviewed(repo("a"));
        state.reviewed(repo("b"));
        state.reviewed(repo("a"));
        assert_eq!(state.recent, [repo("a"), repo("b")]);
        for n in 0..20 {
            state.reviewed(repo(&n.to_string()));
        }
        assert_eq!(state.recent.len(), RECENT);
    }

    #[test]
    fn missing_fields_are_the_defaults() {
        let state: State = serde_json::from_str("{}").unwrap();
        assert_eq!(state, State::default());
        let state: State = serde_json::from_str(r#"{"hidden": ["tests"]}"#).unwrap();
        assert_eq!(state.hidden, [Noise::Tests]);
    }
}
