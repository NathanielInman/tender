//! XDG directories and Antigravity brain path discovery with test env overrides.

use std::collections::HashSet;
use std::env;
use std::path::{Path, PathBuf};

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn home_dir() -> PathBuf {
    env_path("HOME").unwrap_or_else(|| PathBuf::from("."))
}

/// Expand leading `~/` to `$HOME/`.
pub fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        home_dir().join(rest)
    } else if raw == "~" {
        home_dir()
    } else {
        PathBuf::from(raw)
    }
}

pub fn config_home() -> PathBuf {
    env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home_dir().join(".config"))
}

pub fn state_home() -> PathBuf {
    env_path("XDG_STATE_HOME").unwrap_or_else(|| home_dir().join(".local/state"))
}

pub fn runtime_home() -> PathBuf {
    env_path("XDG_RUNTIME_DIR").unwrap_or_else(env::temp_dir)
}

/// Where one tender installation keeps its files. Built from the environment once, then passed
/// down, so tests never have to change process-wide variables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    /// Scan only this Antigravity `brain/` root (`TENDER_ANTIGRAVITY_BRAIN_DIR`).
    pub brain_override: Option<PathBuf>,
}

impl Paths {
    pub fn from_env() -> Self {
        Self {
            config_dir: env_path("TENDER_CONFIG_DIR")
                .unwrap_or_else(|| config_home().join("tender")),
            state_dir: env_path("TENDER_STATE_DIR").unwrap_or_else(|| state_home().join("tender")),
            runtime_dir: env_path("TENDER_RUNTIME_DIR")
                .unwrap_or_else(|| runtime_home().join("tender")),
            brain_override: env_path("TENDER_ANTIGRAVITY_BRAIN_DIR"),
        }
    }

    /// All of it under one directory, for tests.
    pub fn rooted(dir: &Path) -> Self {
        Self {
            config_dir: dir.join("config"),
            state_dir: dir.join("state"),
            runtime_dir: dir.join("runtime"),
            brain_override: Some(dir.join("brain")),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn style_file(&self) -> PathBuf {
        self.config_dir.join("style.css")
    }

    pub fn state_file(&self) -> PathBuf {
        self.state_dir.join("state.json")
    }

    pub fn ledger_file(&self) -> PathBuf {
        self.state_dir.join("ledger.jsonl")
    }

    /// Credit balances read or reported, and the refills seen between them.
    pub fn credits_file(&self) -> PathBuf {
        self.state_dir.join("credits.json")
    }

    /// Credits spent at other services, as reported with `tender credits spend`.
    pub fn credits_ledger_file(&self) -> PathBuf {
        self.state_dir.join("credits-ledger.jsonl")
    }

    pub fn batches_dir(&self) -> PathBuf {
        self.state_dir.join("batches")
    }

    /// Paid images that could not be written where they were asked for.
    pub fn recovered_dir(&self) -> PathBuf {
        self.state_dir.join("recovered")
    }

    pub fn board_socket(&self) -> PathBuf {
        self.runtime_dir.join("board.sock")
    }

    pub fn board_lock(&self) -> PathBuf {
        self.runtime_dir.join("board.lock")
    }

    pub fn board_log(&self) -> PathBuf {
        self.runtime_dir.join("board.log")
    }

    pub fn active_dir(&self) -> PathBuf {
        self.runtime_dir.join("active")
    }

    pub fn brain_dirs(&self, extra: &[String]) -> Vec<PathBuf> {
        match &self.brain_override {
            Some(p) => vec![p.clone()],
            None => discover_antigravity_brain_dirs(extra),
        }
    }
}

pub fn waybar_dir() -> PathBuf {
    config_home().join("waybar")
}

/// Discover Antigravity `brain/` roots where agent `transcript.jsonl` logs live.
fn discover_antigravity_brain_dirs(extra: &[String]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |p: PathBuf| {
        if p.is_dir() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };

    let home = home_dir();
    let t3_agy = home.join(".t3/userdata/providers/antigravity");
    if let Ok(entries) = std::fs::read_dir(&t3_agy) {
        for entry in entries.flatten() {
            let brain = entry.path().join("antigravity-acp/brain");
            push_unique(brain);
        }
    }

    push_unique(home.join(".gemini/antigravity/brain"));

    for raw in extra {
        push_unique(expand_tilde(raw));
    }

    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_tilde_paths() {
        let home = home_dir();
        assert_eq!(expand_tilde("~/Sites/tender"), home.join("Sites/tender"));
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("/tmp/tender"), PathBuf::from("/tmp/tender"));
    }
}
