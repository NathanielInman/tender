//! Persistent Prepay wallet state, append-only API spend ledger, and active call guards.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::config::{Config, MAX_DEPOSIT_USD};
use crate::store::{FileLock, unique_suffix, write_atomic};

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
        let state: Self = match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).with_context(|| {
                format!(
                    "{} is unreadable, so paid calls are refused (fix it, or move it away to start over)",
                    path.display()
                )
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self {
                deposit_usd: cfg.default_deposit_usd,
                ..Self::default()
            },
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        state
            .validate()
            .with_context(|| format!("{} is not usable", path.display()))?;
        Ok(state)
    }

    fn validate(&self) -> Result<()> {
        if !(0.0..=MAX_DEPOSIT_USD).contains(&self.deposit_usd) {
            bail!("the deposit must be between $0 and ${MAX_DEPOSIT_USD}");
        }
        Ok(())
    }

    /// Lock serializing every change to `state.json` and every spend reservation.
    pub fn lock(path: &Path) -> Result<FileLock> {
        FileLock::exclusive(&path.with_extension("lock"))
    }

    /// Change state against the latest version on disk. A caller that loaded a copy before a
    /// long request must not save that copy: it would undo a lock or top-up made meanwhile.
    pub fn update<R>(
        path: &Path,
        cfg: &Config,
        change: impl FnOnce(&mut Self) -> R,
    ) -> Result<(Self, R)> {
        let _lock = Self::lock(path)?;
        let mut state = Self::load(path, cfg)?;
        let out = change(&mut state);
        state.validate()?;
        let raw = serde_json::to_string_pretty(&state)?;
        write_atomic(path, format!("{raw}\n").as_bytes())?;
        Ok((state, out))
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
    /// The API gave no usage, so `cost_usd` is tender's estimate.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_path: Option<String>,
    /// Batch id and item key. Together they identify one billed item, so it is never logged twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    pub http_status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl LedgerEntry {
    pub fn new(ts: DateTime<Utc>, model: &str, service_tier: &str) -> Self {
        Self {
            ts,
            model: model.to_string(),
            service_tier: service_tier.to_string(),
            aspect_ratio: "1:1".to_string(),
            image_size: "1K".to_string(),
            input_tokens: 0,
            image_output_tokens: 0,
            text_thought_tokens: 0,
            cost_usd: 0.0,
            estimated: false,
            tag: None,
            out_path: None,
            batch: None,
            item: None,
            http_status: 200,
            error: None,
        }
    }
}

/// Append one row: one write under the file's lock, on its own line even after a torn one.
pub fn append_ledger_entry(path: &Path, entry: &LedgerEntry) -> Result<()> {
    if !entry.cost_usd.is_finite() || entry.cost_usd < 0.0 {
        bail!("refusing to log a cost of {}", entry.cost_usd);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        f.lock()?;
        if f.metadata()?.len() > 0 {
            let mut last = [0u8];
            f.seek(SeekFrom::End(-1))?;
            f.read_exact(&mut last)?;
            if last[0] != b'\n' {
                line.insert(0, '\n');
            }
        }
        f.write_all(line.as_bytes())?;
        f.sync_data()
    })()
    .with_context(|| format!("writing {}", path.display()))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ledger {
    pub entries: Vec<LedgerEntry>,
    /// 1-based numbers of lines holding something unreadable. Spend may be missing.
    pub bad_lines: Vec<usize>,
}

/// Rows in one line. Interleaved writes from old versions left several rows on one line, or a
/// torn row in front of a whole one; both are read. `false` when anything was unreadable.
fn parse_ledger_line(line: &str, out: &mut Vec<LedgerEntry>) -> bool {
    let mut rows = serde_json::Deserializer::from_str(line).into_iter::<LedgerEntry>();
    while let Some(row) = rows.next() {
        match row {
            Ok(e) => out.push(e),
            Err(_) => {
                let from = rows.byte_offset().max(1).min(line.len());
                if let Some(tail) = line.get(from..)
                    && let Some(i) = tail.find("{\"ts\":")
                {
                    parse_ledger_line(&tail[i..], out);
                }
                return false;
            }
        }
    }
    true
}

impl Ledger {
    fn parse(raw: &str) -> Self {
        let mut led = Self::default();
        for (i, line) in raw.lines().enumerate() {
            if !line.trim().is_empty() && !parse_ledger_line(line.trim(), &mut led.entries) {
                led.bad_lines.push(i + 1);
            }
        }
        led
    }

    pub fn load(path: &Path) -> Result<Self> {
        let read = || -> std::io::Result<String> {
            let mut f = std::fs::File::open(path)?;
            f.lock_shared()?;
            let mut raw = Vec::new();
            f.read_to_end(&mut raw)?;
            Ok(String::from_utf8_lossy(&raw).into_owned())
        };
        match read() {
            Ok(raw) => Ok(Self::parse(&raw)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Rewrite the file with only its readable rows, keeping the original beside it.
    /// Returns the copy's path and how many lines were unreadable.
    pub fn repair(path: &Path) -> Result<Option<(PathBuf, usize)>> {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        f.lock()?;
        let mut raw = Vec::new();
        f.read_to_end(&mut raw)?;
        let led = Self::parse(&String::from_utf8_lossy(&raw));
        if led.bad_lines.is_empty() {
            return Ok(None);
        }
        let kept = path.with_file_name(format!("ledger.bad-{}.jsonl", unique_suffix()));
        write_atomic(&kept, &raw)?;
        let mut clean = String::new();
        for e in &led.entries {
            clean.push_str(&serde_json::to_string(e)?);
            clean.push('\n');
        }
        f.set_len(0)?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(clean.as_bytes())?;
        f.sync_data()?;
        Ok(Some((kept, led.bad_lines.len())))
    }
}

/// What is bought but not yet in the ledger.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Activity {
    /// Calls waiting on a response right now.
    pub in_flight: usize,
    /// Batches still being worked on.
    pub batches_running: usize,
    /// Finished batches whose images have not been collected.
    pub batches_ready: usize,
    /// Submits whose outcome is unknown.
    pub batches_unresolved: usize,
    /// Batches far past the deadline that nothing has polled.
    pub batches_stale: usize,
    /// Batch records that could not be read.
    pub batches_unreadable: usize,
    /// Estimated cost of all of the above.
    pub reserved_usd: f64,
}

impl Activity {
    pub fn pending_batches(&self) -> usize {
        self.batches_running + self.batches_ready + self.batches_unresolved + self.batches_stale
    }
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
    pub activity: Activity,
    pub api_active: bool,
    pub exhausted_402: bool,
    pub api_locked: bool,
    pub recent: Vec<LedgerEntry>,
}

impl WalletSummary {
    /// At or near the cap, or the API said the balance is gone.
    pub fn is_critical(&self, cfg: &Config) -> bool {
        self.exhausted_402 || self.saturation_pct >= f64::from(cfg.api_warn_pct)
    }
}

pub fn summarize_wallet(
    state: &State,
    entries: &[LedgerEntry],
    cfg: &Config,
    now: DateTime<Utc>,
    activity: Activity,
) -> WalletSummary {
    let today_local = now.with_timezone(&Local).date_naive();
    let mut spent_usd = 0.0f64;
    let mut calls_in_cycle = 0u32;
    let mut today_spent_usd = 0.0f64;
    let mut today_calls = 0u32;
    let mut cycle_entries = Vec::new();

    for e in entries {
        let is_call = e.http_status == 200 || e.cost_usd > 0.0;
        // Today is a calendar day: starting a new cycle does not change what it cost.
        if e.ts.with_timezone(&Local).date_naive() == today_local {
            today_spent_usd += e.cost_usd.max(0.0);
            today_calls += u32::from(is_call);
        }
        if state.cycle_since.is_some_and(|since| e.ts < since) {
            continue;
        }
        spent_usd += e.cost_usd.max(0.0);
        calls_in_cycle += u32::from(is_call);
        cycle_entries.push(e);
    }

    let recent = cycle_entries.into_iter().rev().take(30).cloned().collect();

    let deposit = state.deposit_usd.max(0.0);
    let remaining_usd = if state.exhausted_402_at.is_some() {
        0.0
    } else {
        (deposit - spent_usd).max(0.0)
    };
    let saturation_pct = if state.exhausted_402_at.is_some() || deposit <= 0.0 {
        100.0
    } else {
        (spent_usd / deposit * 100.0).clamp(0.0, 100.0)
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
        activity,
        api_active: activity.in_flight > 0 || activity.batches_running > 0 || within_hold,
        exhausted_402: state.exhausted_402_at.is_some(),
        api_locked: state.api_locked,
        recent,
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
struct Marker {
    /// Estimated cost, counted against the deposit until the real cost is logged.
    est_usd: f64,
    /// The owner's start time, so a reused pid does not keep a dead marker alive.
    started: u64,
}

#[cfg(target_os = "linux")]
fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may hold spaces and parentheses; fields resume after the last one.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(not(target_os = "linux"))]
fn process_start_ticks(_pid: u32) -> Option<u64> {
    None
}

/// Marker file kept on disk while a paid Gemini API call is in flight.
pub struct ActiveGuard {
    path: PathBuf,
}

impl ActiveGuard {
    pub fn acquire(dir: &Path, est_usd: f64) -> Result<Self> {
        let pid = std::process::id();
        let suffix = unique_suffix();
        let path = dir.join(&suffix);
        let guard = Self { path };
        guard.write(Marker {
            est_usd,
            started: process_start_ticks(pid).unwrap_or(0),
        })?;
        Ok(guard)
    }

    fn write(&self, marker: Marker) -> Result<()> {
        write_atomic(&self.path, serde_json::to_string(&marker)?.as_bytes())
    }

    /// Stop counting the estimate: something else on disk now accounts for it.
    pub fn release_estimate(&self) -> Result<()> {
        self.write(Marker {
            est_usd: 0.0,
            started: process_start_ticks(std::process::id()).unwrap_or(0),
        })
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn marker_is_alive(path: &Path, marker: &Marker) -> bool {
    let Some(pid) = path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|n| n.split_once('-'))
        .and_then(|(pid, _)| pid.parse::<u32>().ok())
    else {
        return false;
    };
    #[cfg(target_os = "linux")]
    {
        match process_start_ticks(pid) {
            Some(t) => marker.started == 0 || marker.started == t,
            None => false,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, marker);
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .is_ok_and(|mt| mt.elapsed().is_ok_and(|d| d.as_secs() < 900))
    }
}

/// How many calls are in flight and their estimated cost. Clears markers of dead processes.
pub fn live_markers(dir: &Path) -> (usize, f64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0.0);
    };
    let mut alive = 0usize;
    let mut est = 0.0f64;
    for entry in entries.flatten() {
        let p = entry.path();
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if hidden || !p.is_file() {
            continue;
        }
        let marker: Marker = std::fs::read_to_string(&p)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        if marker_is_alive(&p, &marker) {
            alive += 1;
            est += marker.est_usd.max(0.0);
        } else {
            let _ = std::fs::remove_file(&p);
        }
    }
    (alive, est)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use chrono::Duration;

    fn row(cost: f64) -> LedgerEntry {
        LedgerEntry {
            cost_usd: cost,
            ..LedgerEntry::new(Utc::now(), "gemini-nano-banana-2.1", "standard")
        }
    }

    #[test]
    fn cycle_since_filters_prior_entries_but_not_today() {
        let now = Utc::now();
        let old = LedgerEntry {
            ts: now - Duration::days(3),
            ..row(40.0)
        };
        let before_reset = LedgerEntry {
            ts: now,
            ..row(2.0)
        };
        let cur = LedgerEntry {
            ts: now + Duration::milliseconds(2),
            ..row(12.5)
        };
        let state = State {
            cycle_since: Some(now + Duration::milliseconds(1)),
            last_api_call_at: Some(now),
            ..State::default()
        };
        let wallet = summarize_wallet(
            &state,
            &[old, before_reset, cur],
            &Config::default(),
            now,
            Activity::default(),
        );
        assert!((wallet.spent_usd - 12.5).abs() < 1e-9);
        assert!((wallet.remaining_usd - 87.5).abs() < 1e-9);
        assert!((wallet.today_spent_usd - 14.5).abs() < 1e-9);
        assert_eq!(wallet.calls_in_cycle, 1);
        assert!(wallet.api_active);
    }

    #[test]
    fn exhausted_402_forces_full_saturation() {
        let now = Utc::now();
        let state = State {
            exhausted_402_at: Some(now),
            ..State::default()
        };
        let wallet = summarize_wallet(&state, &[], &Config::default(), now, Activity::default());
        assert!(wallet.exhausted_402);
        assert!((wallet.remaining_usd - 0.0).abs() < 1e-9);
        assert!((wallet.saturation_pct - 100.0).abs() < 1e-9);
    }

    #[test]
    fn a_finished_batch_waiting_to_be_collected_is_not_active_spending() {
        let act = Activity {
            batches_ready: 1,
            batches_stale: 1,
            ..Activity::default()
        };
        let w = summarize_wallet(&State::default(), &[], &Config::default(), Utc::now(), act);
        assert!(!w.api_active);
        assert_eq!(w.activity.pending_batches(), 2);
    }

    #[test]
    fn concurrent_state_updates_all_land() {
        let dir = TempDir::new("state");
        let path = dir.path().join("state.json");
        let cfg = Config::default();
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    for _ in 0..10 {
                        State::update(&path, &cfg, |st| st.deposit_usd += 1.0).unwrap();
                    }
                });
            }
        });
        let st = State::load(&path, &cfg).unwrap();
        assert!((st.deposit_usd - 260.0).abs() < 1e-9, "{}", st.deposit_usd);
    }

    #[test]
    fn an_unusable_deposit_is_never_saved_and_never_loaded() {
        let dir = TempDir::new("state-bad");
        let path = dir.path().join("state.json");
        let cfg = Config::default();
        assert!(State::update(&path, &cfg, |s| s.deposit_usd = f64::INFINITY).is_err());
        assert!(!path.exists());
        std::fs::write(&path, "{\"api_locked\": true, \"depo").unwrap();
        assert!(State::load(&path, &cfg).is_err());
        assert!(State::update(&path, &cfg, |s| s.api_locked = false).is_err());
        std::fs::write(&path, "{\"deposit_usd\": -4}").unwrap();
        assert!(State::load(&path, &cfg).is_err());
    }

    #[test]
    fn concurrent_appends_all_land() {
        let dir = TempDir::new("ledger");
        let path = dir.path().join("ledger.jsonl");
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    for _ in 0..10 {
                        append_ledger_entry(&path, &row(0.10)).unwrap();
                    }
                });
            }
        });
        let led = Ledger::load(&path).unwrap();
        assert_eq!(led.entries.len(), 160);
        assert!(led.bad_lines.is_empty());
    }

    #[test]
    fn a_torn_line_is_reported_and_never_swallows_the_next_row() {
        let dir = TempDir::new("ledger-torn");
        let path = dir.path().join("ledger.jsonl");
        append_ledger_entry(&path, &row(5.0)).unwrap();
        let mut raw = std::fs::read_to_string(&path).unwrap();
        raw.push_str("{\"ts\":\"2026-11-29T14:1");
        std::fs::write(&path, &raw).unwrap();
        append_ledger_entry(&path, &row(50.0)).unwrap();

        let led = Ledger::load(&path).unwrap();
        assert_eq!(led.entries.len(), 2);
        assert!((led.entries[1].cost_usd - 50.0).abs() < 1e-9);
        assert_eq!(led.bad_lines, vec![2]);

        let (kept, n) = Ledger::repair(&path).unwrap().unwrap();
        assert_eq!(n, 1);
        assert!(std::fs::read_to_string(kept).unwrap().contains("14:1"));
        let led = Ledger::load(&path).unwrap();
        assert_eq!(led.entries.len(), 2);
        assert!(led.bad_lines.is_empty());
        assert!(Ledger::repair(&path).unwrap().is_none());
    }

    #[test]
    fn rows_an_old_version_merged_onto_one_line_are_all_read() {
        let a = serde_json::to_string(&row(1.0)).unwrap();
        let b = serde_json::to_string(&row(2.0)).unwrap();
        let merged = Ledger::parse(&format!("{a}{b}\n"));
        assert_eq!(merged.entries.len(), 2);
        assert!(merged.bad_lines.is_empty());
        let torn = Ledger::parse(&format!("{}{b}\n", &a[..40]));
        assert_eq!(torn.entries.len(), 1);
        assert_eq!(torn.bad_lines, vec![1]);
    }

    #[test]
    fn nonsense_costs_are_not_logged() {
        let dir = TempDir::new("ledger-nan");
        let path = dir.path().join("ledger.jsonl");
        for bad in [f64::NAN, f64::INFINITY, -1.0] {
            assert!(append_ledger_entry(&path, &row(bad)).is_err());
        }
    }

    #[test]
    fn markers_count_while_held_and_dead_ones_are_cleared() {
        let dir = TempDir::new("markers");
        let a = ActiveGuard::acquire(dir.path(), 0.25).unwrap();
        let b = ActiveGuard::acquire(dir.path(), 0.50).unwrap();
        assert_eq!(live_markers(dir.path()).0, 2);
        assert!((live_markers(dir.path()).1 - 0.75).abs() < 1e-9);
        a.release_estimate().unwrap();
        assert!((live_markers(dir.path()).1 - 0.50).abs() < 1e-9);
        drop((a, b));
        assert_eq!(live_markers(dir.path()).0, 0);

        let dead = dir.path().join("4194305-dead");
        std::fs::write(&dead, "{\"est_usd\":9.0,\"started\":1}").unwrap();
        assert_eq!(live_markers(dir.path()), (0, 0.0));
        assert!(!dead.exists());

        #[cfg(target_os = "linux")]
        {
            // This pid is alive, but the marker's owner started at another time.
            let reused = dir.path().join(format!("{}-reused", std::process::id()));
            std::fs::write(&reused, "{\"est_usd\":9.0,\"started\":1}").unwrap();
            assert_eq!(live_markers(dir.path()), (0, 0.0));
        }
    }
}
