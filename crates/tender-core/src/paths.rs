//! XDG directories and Antigravity brain path discovery with test env overrides.

use std::collections::HashSet;
use std::env;
use std::path::PathBuf;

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

pub fn config_dir() -> PathBuf {
    env_path("TENDER_CONFIG_DIR").unwrap_or_else(|| config_home().join("tender"))
}

pub fn state_dir() -> PathBuf {
    env_path("TENDER_STATE_DIR").unwrap_or_else(|| state_home().join("tender"))
}

pub fn runtime_dir() -> PathBuf {
    env_path("TENDER_RUNTIME_DIR").unwrap_or_else(|| runtime_home().join("tender"))
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn style_file() -> PathBuf {
    config_dir().join("style.css")
}

pub fn state_file() -> PathBuf {
    state_dir().join("state.json")
}

pub fn ledger_file() -> PathBuf {
    state_dir().join("ledger.jsonl")
}

pub fn board_socket() -> PathBuf {
    runtime_dir().join("board.sock")
}

pub fn active_dir() -> PathBuf {
    runtime_dir().join("active")
}

pub fn batches_dir() -> PathBuf {
    state_dir().join("batches")
}

pub fn waybar_dir() -> PathBuf {
    config_home().join("waybar")
}

/// Discover Antigravity `brain/` roots where agent `transcript.jsonl` logs live.
/// When `TENDER_ANTIGRAVITY_BRAIN_DIR` is set, only that path is returned (for isolated tests).
pub fn discover_antigravity_brain_dirs(extra: &[String]) -> Vec<PathBuf> {
    if let Some(p) = env_path("TENDER_ANTIGRAVITY_BRAIN_DIR") {
        return vec![p];
    }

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
