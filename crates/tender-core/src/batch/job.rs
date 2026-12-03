//! Local batch records (`batches/<id>.json`): what was bought, and whether it was collected.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use super::manifest::{BatchItemSpec, estimate_item};
use crate::ledger::Activity;
use crate::models::{ImageModelSpec, estimate_cost_usd, resolve_model};
use crate::store::{FileLock, write_atomic};

/// Written before the submit request goes out. A record still in this state was interrupted, or
/// its answer was lost, and may have been bought.
pub const SUBMITTING: &str = "TENDER_SUBMITTING";
/// The owner gave up on it.
pub const DISCARDED: &str = "TENDER_DISCARDED";
pub const INTENT_PREFIX: &str = "submit-";

/// A submit answers well within this.
const SUBMIT_MINUTES: i64 = 15;
/// Google expires batches after 48 hours.
const LIFETIME_HOURS: i64 = 50;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchStats {
    pub request_count: u64,
    pub successful_request_count: u64,
    pub failed_request_count: u64,
    pub pending_request_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BatchJobItem {
    pub key: String,
    pub out_path: PathBuf,
    pub aspect_ratio: String,
    pub image_size: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    pub prompt_preview: String,
    /// `pending`, `ok`, `error` (no image, and retrying will not help) or `unsaved` (paid for,
    /// but not written to `out_path` yet).
    pub status: String,
    pub cost_usd: f64,
    #[serde(default)]
    pub est_cost_usd: f64,
    pub input_tokens: u64,
    pub image_output_tokens: u64,
    pub text_thought_tokens: u64,
    /// Where the image went, when that is not `out_path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_as: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BatchJobRecord {
    pub batch_name: String,
    pub short_id: String,
    pub model: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub state: String,
    pub input_mode: String,
    #[serde(default)]
    pub est_cost_usd: f64,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collected_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<BatchStats>,
    pub items: Vec<BatchJobItem>,
}

fn preview_prompt(prompt: &str) -> String {
    let collapsed = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(72).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

impl BatchJobItem {
    pub fn new(spec: &ImageModelSpec, item: &BatchItemSpec) -> Self {
        Self {
            key: item.key.clone(),
            out_path: item.out_path.clone(),
            aspect_ratio: item.aspect_ratio.clone(),
            image_size: item.image_size.clone(),
            tag: item.tag.clone(),
            prompt_preview: preview_prompt(&item.prompt),
            status: "pending".to_string(),
            cost_usd: 0.0,
            est_cost_usd: estimate_item(spec, item),
            input_tokens: 0,
            image_output_tokens: 0,
            text_thought_tokens: 0,
            saved_as: None,
            error: None,
        }
    }
}

impl BatchJobRecord {
    /// Still has (or may have) images to fetch.
    pub fn is_outstanding(&self) -> bool {
        self.collected_at.is_none() && !is_failed_like_state(&self.state)
    }

    /// Estimated cost that is not in the ledger yet.
    pub fn reserved_usd(&self) -> f64 {
        if !self.is_outstanding() {
            return 0.0;
        }
        let spec = resolve_model(&self.model).ok();
        // Records from before 0.2 carry no estimates.
        let est = |i: &BatchJobItem| match spec {
            Some(s) if i.est_cost_usd <= 0.0 => estimate_cost_usd(s, "batch", &i.image_size, 0),
            _ => i.est_cost_usd.max(0.0),
        };
        let open: f64 = self
            .items
            .iter()
            .filter(|i| i.status == "pending")
            .map(est)
            .sum();
        if self.items.is_empty() {
            self.est_cost_usd.max(0.0)
        } else {
            open
        }
    }

    #[cfg(test)]
    pub fn sample(id: &str, state: &str) -> Self {
        let now = Utc::now();
        Self {
            batch_name: normalize_batch_name(id),
            short_id: id.into(),
            model: "gemini-nano-banana-2.1".into(),
            display_name: id.into(),
            tag: None,
            created_at: now,
            updated_at: now,
            state: state.into(),
            input_mode: "inline".into(),
            est_cost_usd: 0.0,
            overwrite: false,
            fingerprint: None,
            collected_at: None,
            last_error: None,
            stats: None,
            items: Vec::new(),
        }
    }
}

pub fn normalize_batch_name(id: &str) -> String {
    format!("batches/{}", short_batch_id(id))
}

pub fn short_batch_id(name: &str) -> String {
    let trimmed = name.trim().trim_start_matches('/');
    trimmed
        .strip_prefix("batches/")
        .unwrap_or(trimmed)
        .to_string()
}

/// Ids become file names and URL path segments, so only plain ones are accepted.
pub fn validate_short_id(short_id: &str) -> Result<()> {
    let plain = !short_id.is_empty()
        && short_id.len() <= 128
        && !short_id.starts_with('.')
        && short_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain {
        bail!("invalid batch id `{short_id}`");
    }
    Ok(())
}

pub fn is_succeeded_state(state: &str) -> bool {
    state.ends_with("_SUCCEEDED")
}

pub fn is_failed_like_state(state: &str) -> bool {
    state.ends_with("_FAILED")
        || state.ends_with("_CANCELLED")
        || state.ends_with("_EXPIRED")
        || state == DISCARDED
}

pub fn is_terminal_state(state: &str) -> bool {
    is_succeeded_state(state) || is_failed_like_state(state)
}

pub fn save_job_atomic(dir: &Path, job: &BatchJobRecord) -> Result<()> {
    validate_short_id(&job.short_id)?;
    let raw = serde_json::to_string_pretty(job)?;
    write_atomic(
        &dir.join(format!("{}.json", job.short_id)),
        format!("{raw}\n").as_bytes(),
    )
}

/// Held for the whole of a poll, collect or cancel of one batch.
pub fn lock_job(dir: &Path, id: &str) -> Result<FileLock> {
    let short_id = short_batch_id(id);
    validate_short_id(&short_id)?;
    FileLock::exclusive(&dir.join(format!("{short_id}.lock")))
}

/// Whether some process is working on this batch right now.
pub fn is_locked(dir: &Path, short_id: &str) -> bool {
    matches!(
        FileLock::try_exclusive(&dir.join(format!("{short_id}.lock"))),
        Ok(None)
    )
}

/// `None` when there is no record. An unreadable record is an error, not a missing one.
pub fn load_job(dir: &Path, id: &str) -> Result<Option<BatchJobRecord>> {
    let short_id = short_batch_id(id);
    validate_short_id(&short_id)?;
    let path = dir.join(format!("{short_id}.json"));
    match std::fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .with_context(|| format!("parsing {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn remove_job(dir: &Path, id: &str) -> Result<()> {
    let short_id = short_batch_id(id);
    validate_short_id(&short_id)?;
    std::fs::remove_file(dir.join(format!("{short_id}.json")))
        .with_context(|| format!("removing the record of {short_id}"))?;
    let _ = std::fs::remove_file(dir.join(format!("{short_id}.lock")));
    Ok(())
}

/// All records, oldest first, and the paths of any that could not be read.
pub fn load_all_jobs(dir: &Path) -> (Vec<BatchJobRecord>, Vec<PathBuf>) {
    let mut jobs = Vec::new();
    let mut bad = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (jobs, bad);
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if hidden || p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        match std::fs::read_to_string(&p) {
            Ok(raw) => match serde_json::from_str::<BatchJobRecord>(&raw) {
                Ok(job) => jobs.push(job),
                Err(_) => bad.push(p),
            },
            // Removed while listing.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => bad.push(p),
        }
    }
    jobs.sort_by_key(|j| j.created_at);
    (jobs, bad)
}

pub fn outstanding_jobs(dir: &Path) -> Vec<BatchJobRecord> {
    load_all_jobs(dir)
        .0
        .into_iter()
        .filter(BatchJobRecord::is_outstanding)
        .collect()
}

pub fn count_batches(dir: &Path, now: DateTime<Utc>) -> Activity {
    let (jobs, bad) = load_all_jobs(dir);
    let mut act = Activity {
        batches_unreadable: bad.len(),
        ..Activity::default()
    };
    for job in jobs.iter().filter(|j| j.is_outstanding()) {
        act.reserved_usd += job.reserved_usd();
        let age = now - job.created_at;
        if is_succeeded_state(&job.state) {
            act.batches_ready += 1;
        } else if job.state == SUBMITTING {
            if age < Duration::minutes(SUBMIT_MINUTES) {
                act.batches_running += 1;
            } else {
                act.batches_unresolved += 1;
            }
        } else if age < Duration::hours(LIFETIME_HOURS) {
            act.batches_running += 1;
        } else {
            act.batches_stale += 1;
        }
    }
    act
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn counts_each_kind_of_batch() {
        let dir = TempDir::new("jobs");
        let d = dir.path();
        let now = Utc::now();
        let save = |id: &str, state: &str, age_h: i64, collected: bool| {
            let mut j = BatchJobRecord::sample(id, state);
            j.created_at = now - Duration::hours(age_h);
            j.est_cost_usd = 1.0;
            j.collected_at = collected.then_some(now);
            save_job_atomic(d, &j).unwrap();
        };
        save("run", "BATCH_STATE_RUNNING", 1, false);
        save("new-state", "BATCH_STATE_PAUSED", 1, false);
        save("old-run", "BATCH_STATE_RUNNING", 700, false);
        save("ready", "BATCH_STATE_SUCCEEDED", 700, false);
        save("done", "BATCH_STATE_SUCCEEDED", 1, true);
        save("cancelled", "BATCH_STATE_CANCELLED", 1, false);
        save("failed", "BATCH_STATE_FAILED", 1, false);
        save("dropped", DISCARDED, 1, false);
        save("sending", SUBMITTING, 0, false);
        save("lost", SUBMITTING, 2, false);
        std::fs::write(d.join("bad.json"), "{").unwrap();

        let a = count_batches(d, now);
        assert_eq!(a.batches_running, 3);
        assert_eq!(a.batches_stale, 1);
        assert_eq!(a.batches_ready, 1);
        assert_eq!(a.batches_unresolved, 1);
        assert_eq!(a.batches_unreadable, 1);
        assert!((a.reserved_usd - 6.0).abs() < 1e-9, "{}", a.reserved_usd);
    }

    #[test]
    fn only_items_not_yet_billed_stay_reserved() {
        let spec = resolve_model("nb2.1").unwrap();
        let mk = |status: &str| {
            let mut i = BatchJobItem::new(
                spec,
                &BatchItemSpec {
                    key: status.into(),
                    prompt: "p".into(),
                    out_path: "x.png".into(),
                    aspect_ratio: "1:1".into(),
                    image_size: "1K".into(),
                    refs: vec![],
                    tag: None,
                },
            );
            i.status = status.into();
            i
        };
        let mut j = BatchJobRecord::sample("b", "BATCH_STATE_SUCCEEDED");
        j.items = vec![mk("pending"), mk("ok"), mk("unsaved")];
        assert!((j.reserved_usd() - 0.020).abs() < 1e-9);
        // A record written before estimates existed is still counted.
        j.items[0].est_cost_usd = 0.0;
        assert!((j.reserved_usd() - 0.020).abs() < 1e-9);
    }

    #[test]
    fn ids_that_could_leave_the_directory_or_the_endpoint_are_rejected() {
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "../models/x",
            "a?b=c",
            "a b",
            "a:cancel",
        ] {
            assert!(validate_short_id(&short_batch_id(bad)).is_err(), "{bad}");
        }
        assert!(validate_short_id(&short_batch_id("batches/a9sgzmgi6")).is_ok());
    }
}
