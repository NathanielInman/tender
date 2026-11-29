//! Persistent Prepay wallet state, append-only API spend ledger, and active call guards.

use anyhow::{Context, Result};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::Config;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub api_locked: bool,
    pub deposit_usd: f64,
    pub cycle_since: Option<DateTime<Utc>>,
    pub last_api_call_at: Option<DateTime<Utc>>,
    pub exhausted_402_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            api_locked: false,
            deposit_usd: 100.0,
            cycle_since: None,
            last_api_call_at: None,
            exhausted_402_at: None,
            last_error: None,
        }
    }
}

impl State {
    pub fn load(path: &Path, cfg: &Config) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(raw) => {
                serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                deposit_usd: cfg.default_deposit_usd,
                ..Self::default()
            }),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let raw = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, format!("{raw}\n"))?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub ts: DateTime<Utc>,
    pub model: String,
    pub service_tier: String,
    pub aspect_ratio: String,
    pub image_size: String,
    pub input_tokens: u64,
    pub image_output_tokens: u64,
    pub text_thought_tokens: u64,
    pub cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_path: Option<String>,
    pub http_status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn append_ledger_entry(path: &Path, entry: &LedgerEntry) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    let line = serde_json::to_string(entry)?;
    writeln!(f, "{line}")?;
    f.flush()?;
    Ok(())
}

pub fn load_ledger(path: &Path) -> Result<Vec<LedgerEntry>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut entries = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<LedgerEntry>(trimmed) {
            entries.push(entry);
        }
    }
    Ok(entries)
}

#[derive(Debug, Clone, PartialEq)]
pub struct WalletSummary {
    pub deposit_usd: f64,
    pub spent_usd: f64,
    pub remaining_usd: f64,
    pub saturation_pct: f64,
    pub calls_in_cycle: u32,
    pub today_spent_usd: f64,
    pub today_calls: u32,
    pub in_flight_count: usize,
    pub api_active: bool,
    pub exhausted_402: bool,
    pub api_locked: bool,
    pub recent: Vec<LedgerEntry>,
}

pub fn summarize_wallet(
    state: &State,
    entries: &[LedgerEntry],
    cfg: &Config,
    now: DateTime<Utc>,
    in_flight_count: usize,
) -> WalletSummary {
    let today_local = now.with_timezone(&Local).date_naive();
    let mut spent_usd = 0.0f64;
    let mut calls_in_cycle = 0u32;
    let mut today_spent_usd = 0.0f64;
    let mut today_calls = 0u32;
    let mut cycle_entries = Vec::new();

    for e in entries {
        if let Some(since) = state.cycle_since
            && e.ts < since
        {
            continue;
        }
        spent_usd += e.cost_usd.max(0.0);
        if e.http_status == 200 || e.cost_usd > 0.0 {
            calls_in_cycle += 1;
        }
        if e.ts.with_timezone(&Local).date_naive() == today_local {
            today_spent_usd += e.cost_usd.max(0.0);
            if e.http_status == 200 || e.cost_usd > 0.0 {
                today_calls += 1;
            }
        }
        cycle_entries.push(e.clone());
    }

    cycle_entries.reverse();
    cycle_entries.truncate(30);

    let deposit = state.deposit_usd.max(0.0);
    let remaining_usd = if state.exhausted_402_at.is_some() {
        0.0
    } else {
        (deposit - spent_usd).max(0.0)
    };
    let saturation_pct = if state.exhausted_402_at.is_some() {
        100.0
    } else if deposit > 0.0 {
        (spent_usd / deposit * 100.0).clamp(0.0, 100.0)
    } else {
        100.0
    };

    let within_hold = state.last_api_call_at.is_some_and(|last| {
        let elapsed = (now - last).num_seconds();
        elapsed >= 0 && elapsed < cfg.api_active_hold_secs as i64
    });

    WalletSummary {
        deposit_usd: deposit,
        spent_usd,
        remaining_usd,
        saturation_pct,
        calls_in_cycle,
        today_spent_usd,
        today_calls,
        in_flight_count,
        api_active: in_flight_count > 0 || within_hold,
        exhausted_402: state.exhausted_402_at.is_some(),
        api_locked: state.api_locked,
        recent: cycle_entries,
    }
}

/// Marker file kept on disk while a paid Gemini API call is in flight.
pub struct ActiveGuard {
    path: PathBuf,
}

impl ActiveGuard {
    pub fn acquire(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let pid = std::process::id();
        let ms = Utc::now().timestamp_millis();
        let path = dir.join(format!("{pid}-{ms}"));
        std::fs::write(&path, b"1")?;
        Ok(Self { path })
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn marker_is_alive(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some((pid_str, _)) = name.split_once('-') else {
        return false;
    };
    let Ok(pid) = pid_str.parse::<u32>() else {
        return false;
    };
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .is_ok_and(|mt| mt.elapsed().is_ok_and(|d| d.as_secs() < 300))
    }
}

pub fn count_active_markers(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut alive = 0usize;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        if marker_is_alive(&p) {
            alive += 1;
        } else {
            let _ = std::fs::remove_file(&p);
        }
    }
    alive
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn cycle_since_filters_prior_entries() {
        let now = Utc::now();
        let old = LedgerEntry {
            ts: now - Duration::days(3),
            model: "gemini-nano-banana-2.1".into(),
            service_tier: "standard".into(),
            aspect_ratio: "1:1".into(),
            image_size: "1K".into(),
            input_tokens: 10,
            image_output_tokens: 1120,
            text_thought_tokens: 100,
            cost_usd: 40.0,
            tag: None,
            out_path: None,
            http_status: 200,
            error: None,
        };
        let cur = LedgerEntry {
            ts: now - Duration::seconds(30),
            cost_usd: 12.5,
            ..old.clone()
        };
        let state = State {
            deposit_usd: 100.0,
            cycle_since: Some(now - Duration::hours(1)),
            last_api_call_at: Some(cur.ts),
            ..State::default()
        };
        let cfg = Config::default();
        let wallet = summarize_wallet(&state, &[old, cur], &cfg, now, 0);
        assert!((wallet.spent_usd - 12.5).abs() < 1e-9);
        assert!((wallet.remaining_usd - 87.5).abs() < 1e-9);
        assert_eq!(wallet.calls_in_cycle, 1);
        assert!(wallet.api_active);
    }

    #[test]
    fn exhausted_402_forces_full_saturation() {
        let now = Utc::now();
        let state = State {
            deposit_usd: 100.0,
            exhausted_402_at: Some(now),
            ..State::default()
        };
        let wallet = summarize_wallet(&state, &[], &Config::default(), now, 0);
        assert!(wallet.exhausted_402);
        assert!((wallet.remaining_usd - 0.0).abs() < 1e-9);
        assert!((wallet.saturation_pct - 100.0).abs() < 1e-9);
    }
}
