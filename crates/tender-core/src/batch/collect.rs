//! Fetching a finished batch: every billed item is logged once, and no paid image is given up.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::job::{
    BatchJobRecord, is_failed_like_state, is_succeeded_state, load_job, lock_job, save_job_atomic,
    short_batch_id,
};
use super::remote::poll_locked;
use crate::Ctx;
use crate::api::notify_board_refresh;
use crate::http::{ApiClient, MAX_BATCH_RESPONSE_BYTES};
use crate::image_out::{NotAnImage, rescue, write_image};
use crate::ledger::{Ledger, LedgerEntry, State, append_ledger_entry};
use crate::models::{
    ImageModelSpec, UsageBreakdown, cost_or_estimate, estimate_cost_usd, resolve_model,
};
use crate::snapshot::{activity, load_wallet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectItemResult {
    pub key: String,
    pub out_path: PathBuf,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_as: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<(u32, u32)>,
    pub cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectSummary {
    pub batch_name: String,
    pub short_id: String,
    pub model: String,
    pub already_collected: bool,
    pub succeeded_count: usize,
    pub failed_count: usize,
    /// Paid for, kept, but not at the path asked for. Collect again to retry.
    pub unsaved_count: usize,
    pub total_cost_usd: f64,
    pub wallet_spent_usd: f64,
    pub wallet_remaining_usd: f64,
    pub results: Vec<CollectItemResult>,
}

#[derive(Debug)]
pub enum Collected {
    Done(Box<CollectSummary>),
    Pending(Box<BatchJobRecord>),
    /// Failed, cancelled or expired, with nothing to fetch.
    Failed(Box<BatchJobRecord>),
}

pub enum BatchOutputEntries {
    Inlined(Vec<Value>),
    FileLines(Vec<Value>),
}

fn extract_image(resp: &Value) -> Result<Vec<u8>> {
    let candidate = resp
        .get("candidates")
        .and_then(|v| v.as_array())
        .and_then(|c| c.first());
    let parts = candidate
        .and_then(|c| c.pointer("/content/parts"))
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let spoken = |p: &&Value| p.get("thought").and_then(|v| v.as_bool()) != Some(true);
    let data = parts
        .iter()
        .filter(spoken)
        .filter_map(|p| p.get("inlineData").or_else(|| p.get("inline_data")))
        .filter(|i| {
            i.get("mimeType")
                .or_else(|| i.get("mime_type"))
                .and_then(|v| v.as_str())
                .is_some_and(|m| m.starts_with("image/"))
        })
        .filter_map(|i| i.get("data").and_then(|v| v.as_str()))
        .rfind(|d| !d.is_empty());
    if let Some(b64) = data {
        return base64::engine::general_purpose::STANDARD
            .decode(b64)
            .context("decoding base64 image");
    }

    let mut why: Vec<String> = Vec::new();
    for (label, at) in [
        ("blocked", resp.pointer("/promptFeedback/blockReason")),
        (
            "blocked",
            resp.pointer("/promptFeedback/blockReasonMessage"),
        ),
        ("finish", candidate.and_then(|c| c.get("finishReason"))),
        ("finish", candidate.and_then(|c| c.get("finishMessage"))),
    ] {
        if let Some(s) = at.and_then(|v| v.as_str()) {
            why.push(format!("{label}: {s}"));
        }
    }
    why.extend(
        parts
            .iter()
            .filter(spoken)
            .filter_map(|p| p.get("text").and_then(|v| v.as_str()))
            .map(ToOwned::to_owned),
    );
    if why.is_empty() {
        bail!("the model returned no image and no reason");
    }
    bail!("the model returned no image: {}", why.join("; "))
}

fn download_responses_file(client: &ApiClient, file_name: &str) -> Result<Vec<Value>> {
    let id = file_name.trim().trim_start_matches('/');
    let id = id.strip_prefix("files/").unwrap_or(id);
    super::job::validate_short_id(id).context("unusable responsesFile name")?;
    let reply = client.get(
        &format!("/download/v1beta/files/{id}:download?alt=media"),
        MAX_BATCH_RESPONSE_BYTES,
    )?;
    if !reply.is_ok() {
        return Err(client.status_error("downloading batch results", &reply));
    }
    reply
        .body
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            serde_json::from_str(l.trim())
                .with_context(|| format!("parsing batch output JSONL line {}", i + 1))
        })
        .collect()
}

fn extract_output_entries(root: &Value, client: Option<&ApiClient>) -> Result<BatchOutputEntries> {
    let out = root
        .pointer("/metadata/output")
        .or_else(|| root.get("response"))
        .or_else(|| root.get("output"))
        .unwrap_or(root);
    if let Some(arr) = out
        .pointer("/inlinedResponses/inlinedResponses")
        .and_then(|v| v.as_array())
    {
        return Ok(BatchOutputEntries::Inlined(arr.clone()));
    }
    if let Some(file_name) = out.get("responsesFile").and_then(|v| v.as_str()) {
        let client = client.ok_or_else(|| anyhow!("API key required to download `{file_name}`"))?;
        return Ok(BatchOutputEntries::FileLines(download_responses_file(
            client, file_name,
        )?));
    }
    bail!("batch output contained neither `inlinedResponses` nor `responsesFile`")
}

fn match_item_index(
    job: &BatchJobRecord,
    entry: &Value,
    pos: usize,
    is_file_line: bool,
) -> Option<usize> {
    let key = if is_file_line {
        entry.get("key")
    } else {
        entry.pointer("/metadata/key")
    }
    .and_then(|v| v.as_str());
    match key {
        // Never fall back to position for a key we do not know: it would save the wrong image.
        Some(k) => job.items.iter().position(|item| item.key == k),
        None => (pos < job.items.len()).then_some(pos),
    }
}

/// Where applying results writes.
pub struct Sink<'a> {
    pub ledger: &'a Path,
    pub recovered: &'a Path,
    pub batches: &'a Path,
    /// Makes an API message safe to store and print.
    pub scrub: &'a dyn Fn(&str) -> String,
}

/// Log and save every result. Safe to repeat: a billed item is logged once, a saved image is
/// left alone, and an unsaved one is tried again. The record is saved after each item.
pub fn apply_batch_results(
    job: &mut BatchJobRecord,
    spec: &ImageModelSpec,
    entries: &BatchOutputEntries,
    sink: &Sink<'_>,
    now: DateTime<Utc>,
) -> Result<()> {
    let (raw_list, is_file_line) = match entries {
        BatchOutputEntries::Inlined(v) => (v.as_slice(), false),
        BatchOutputEntries::FileLines(v) => (v.as_slice(), true),
    };
    let mut logged: HashSet<String> = Ledger::load(sink.ledger)?
        .entries
        .into_iter()
        .filter(|e| e.batch.as_deref() == Some(job.short_id.as_str()))
        .filter_map(|e| e.item)
        .collect();
    let mut handled = vec![false; job.items.len()];

    for (pos, entry) in raw_list.iter().enumerate() {
        let Some(idx) = match_item_index(job, entry, pos, is_file_line) else {
            continue;
        };
        if std::mem::replace(&mut handled[idx], true) || job.items[idx].status == "ok" {
            continue;
        }
        let item = &job.items[idx];
        let tag = item
            .tag
            .clone()
            .or_else(|| job.tag.clone())
            .unwrap_or_else(|| item.key.clone());
        let row = LedgerEntry {
            aspect_ratio: item.aspect_ratio.clone(),
            image_size: item.image_size.clone(),
            tag: Some(tag),
            out_path: Some(item.out_path.display().to_string()),
            batch: Some(job.short_id.clone()),
            item: Some(item.key.clone()),
            ..LedgerEntry::new(now, spec.id, "batch")
        };

        let failure = entry.get("error").filter(|v| !v.is_null());
        let resp = entry.get("response").unwrap_or(entry);
        let usage = resp
            .get("usageMetadata")
            .or_else(|| resp.get("usage_metadata"))
            .map(UsageBreakdown::from_generate_content_usage)
            .unwrap_or_default();
        let (image, status) = match failure {
            Some(err) => {
                let msg = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| err.to_string());
                let code = err
                    .get("code")
                    .and_then(|v| v.as_u64())
                    .and_then(|c| u16::try_from(c).ok())
                    .unwrap_or(500);
                (Err(anyhow!(msg)), code)
            }
            None => (extract_image(resp), 200),
        };
        let est = if item.est_cost_usd > 0.0 {
            item.est_cost_usd
        } else {
            estimate_cost_usd(spec, "batch", &item.image_size, 0)
        };
        let (cost, estimated) = match &image {
            Ok(_) => cost_or_estimate(spec, "batch", &usage, est),
            // A refusal is billed for whatever usage it reports, and nothing otherwise.
            Err(_) => cost_or_estimate(spec, "batch", &usage, 0.0),
        };
        let problem = image
            .as_ref()
            .err()
            .map(|e| (sink.scrub)(&format!("{e:#}")));

        let key = item.key.clone();
        if logged.insert(key.clone()) {
            append_ledger_entry(
                sink.ledger,
                &LedgerEntry {
                    input_tokens: usage.input_tokens,
                    image_output_tokens: usage.image_output_tokens,
                    text_thought_tokens: usage.text_thought_tokens,
                    cost_usd: cost,
                    estimated: estimated && cost > 0.0,
                    http_status: status,
                    error: problem.clone().map(|p| p.chars().take(400).collect()),
                    ..row
                },
            )
            .with_context(|| format!("item `{key}` is paid for; collect again once this works"))?;
        }

        let overwrite = job.overwrite;
        let item = &mut job.items[idx];
        item.cost_usd = cost;
        item.input_tokens = usage.input_tokens;
        item.image_output_tokens = usage.image_output_tokens;
        item.text_thought_tokens = usage.text_thought_tokens;
        match image {
            Err(_) => {
                item.status = "error".to_string();
                item.error = problem;
            }
            Ok(raw) => match write_image(&raw, &item.out_path, overwrite) {
                Ok(w) => {
                    item.status = "ok".to_string();
                    item.error = None;
                    item.saved_as = (w.path != item.out_path).then_some(w.path);
                }
                Err(e) => {
                    // Not an image: fetching the same bytes again will not help.
                    let hopeless = e.downcast_ref::<NotAnImage>().is_some();
                    item.status = if hopeless { "error" } else { "unsaved" }.to_string();
                    item.error = Some(format!("{e:#}"));
                    if item.saved_as.as_ref().is_none_or(|p| !p.exists()) {
                        item.saved_as = rescue(sink.recovered, &item.out_path, &raw).ok();
                    }
                }
            },
        }
        save_job_atomic(sink.batches, job)?;
    }

    for (item, was_handled) in job.items.iter_mut().zip(handled) {
        if !was_handled && item.status == "pending" {
            item.status = "error".to_string();
            item.error = Some("missing response in batch output".to_string());
        }
    }
    if job.items.iter().all(|i| i.status != "unsaved") {
        job.collected_at = Some(now);
    }
    job.updated_at = now;
    save_job_atomic(sink.batches, job)
}

fn summarize(ctx: &Ctx, job: &BatchJobRecord, already: bool) -> CollectSummary {
    let now = Utc::now();
    let wallet = State::load(&ctx.paths.state_file(), &ctx.cfg)
        .and_then(|s| load_wallet(ctx, &s, activity(&ctx.paths, now), now))
        .map(|(w, _)| (w.spent_usd, w.remaining_usd))
        .unwrap_or_default();
    let count = |s: &str| job.items.iter().filter(|i| i.status == s).count();
    CollectSummary {
        batch_name: job.batch_name.clone(),
        short_id: job.short_id.clone(),
        model: job.model.clone(),
        already_collected: already,
        succeeded_count: count("ok"),
        failed_count: job.items.len() - count("ok") - count("unsaved"),
        unsaved_count: count("unsaved"),
        total_cost_usd: job.items.iter().map(|i| i.cost_usd).sum(),
        wallet_spent_usd: wallet.0,
        wallet_remaining_usd: wallet.1,
        results: job
            .items
            .iter()
            .map(|i| CollectItemResult {
                key: i.key.clone(),
                out_path: i.out_path.clone(),
                status: i.status.clone(),
                saved_as: i.saved_as.clone(),
                dimensions: (i.status == "ok")
                    .then(|| {
                        image::image_dimensions(i.saved_as.as_ref().unwrap_or(&i.out_path)).ok()
                    })
                    .flatten(),
                cost_usd: i.cost_usd,
                error: i.error.clone(),
            })
            .collect(),
    }
}

/// The summary of a batch that needs no further collecting, without asking the API.
pub fn already_collected(ctx: &Ctx, id: &str) -> Result<Option<CollectSummary>> {
    Ok(load_job(&ctx.paths.batches_dir(), id)?
        .filter(|j| j.collected_at.is_some())
        .map(|j| summarize(ctx, &j, true)))
}

pub fn collect_batch(ctx: &Ctx, client: &ApiClient, id: &str) -> Result<Collected> {
    let dir = ctx.paths.batches_dir();
    let short_id = short_batch_id(id);
    // Held from the check to the last write, so two collects cannot both log this batch.
    let _lock = lock_job(&dir, &short_id)?;
    if let Some(done) = already_collected(ctx, &short_id)? {
        return Ok(Collected::Done(Box::new(done)));
    }
    if load_job(&dir, &short_id)?.is_none() {
        bail!(
            "no local record of batch {short_id}, so tender does not know where its images go (`tender batch status` lists what it tracks)"
        );
    }

    let (mut job, raw) = poll_locked(ctx, client, &short_id)?;
    let failed = is_failed_like_state(&job.state);
    if !failed && !is_succeeded_state(&job.state) {
        return Ok(Collected::Pending(Box::new(job)));
    }
    let entries = match extract_output_entries(&raw, Some(client)) {
        Ok(e) => e,
        Err(_) if failed => return Ok(Collected::Failed(Box::new(job))),
        Err(e) => return Err(e),
    };
    // A batch cancelled partway may still hold images that finished first.
    if failed
        && let BatchOutputEntries::Inlined(v) | BatchOutputEntries::FileLines(v) = &entries
        && v.is_empty()
    {
        return Ok(Collected::Failed(Box::new(job)));
    }

    let spec = resolve_model(&job.model)?;
    let now = Utc::now();
    apply_batch_results(
        &mut job,
        spec,
        &entries,
        &Sink {
            ledger: &ctx.paths.ledger_file(),
            recovered: &ctx.paths.recovered_dir(),
            batches: &dir,
            scrub: &|m| client.scrub(m),
        },
        now,
    )?;
    let _ = State::update(&ctx.paths.state_file(), &ctx.cfg, |s| {
        s.last_api_call_at = Some(now);
    });
    notify_board_refresh(&ctx.paths);
    Ok(Collected::Done(Box::new(summarize(ctx, &job, false))))
}

#[cfg(test)]
mod tests {
    use super::super::job::BatchJobItem;
    use super::super::manifest::BatchItemSpec;
    use super::*;
    use crate::image_out::tiny_png;
    use crate::testing::TempDir;
    use serde_json::json;

    fn item(key: &str, out: PathBuf) -> BatchJobItem {
        BatchJobItem::new(
            resolve_model("nb2.1").unwrap(),
            &BatchItemSpec {
                key: key.into(),
                prompt: key.into(),
                out_path: out,
                aspect_ratio: "1:1".into(),
                image_size: "1K".into(),
                refs: vec![],
                tag: None,
            },
        )
    }

    fn good(key: &str) -> Value {
        let b64 = base64::engine::general_purpose::STANDARD.encode(tiny_png());
        json!({
            "metadata": { "key": key },
            "response": {
                "candidates": [{ "content": { "parts": [
                    { "thought": true, "inlineData": { "mimeType": "image/png", "data": "AAAA" } },
                    { "inlineData": { "mimeType": "image/png", "data": b64 } }
                ]}}],
                "usageMetadata": {
                    "promptTokenCount": 17,
                    "candidatesTokenCount": 1317,
                    "thoughtsTokenCount": 760,
                    "candidatesTokensDetails": [{ "modality": "IMAGE", "tokenCount": 1120 }]
                }
            }
        })
    }

    const COST: f64 = 0.0204015;

    struct Rig {
        dir: TempDir,
        job: BatchJobRecord,
    }

    impl Rig {
        fn new(keys: &[&str]) -> Self {
            let dir = TempDir::new("collect");
            let mut job = BatchJobRecord::sample("test123", "BATCH_STATE_SUCCEEDED");
            job.items = keys
                .iter()
                .map(|k| item(k, dir.path().join(format!("out/{k}.png"))))
                .collect();
            Self { dir, job }
        }

        fn apply(&mut self, entries: Vec<Value>) -> Result<()> {
            let d = self.dir.path();
            apply_batch_results(
                &mut self.job,
                resolve_model("nb2.1").unwrap(),
                &BatchOutputEntries::Inlined(entries),
                &Sink {
                    ledger: &d.join("ledger.jsonl"),
                    recovered: &d.join("recovered"),
                    batches: &d.join("batches"),
                    scrub: &str::to_owned,
                },
                Utc::now(),
            )
        }

        fn rows(&self) -> Vec<LedgerEntry> {
            Ledger::load(&self.dir.path().join("ledger.jsonl"))
                .unwrap()
                .entries
        }

        fn spent(&self) -> f64 {
            self.rows().iter().map(|e| e.cost_usd).sum()
        }

        fn statuses(&self) -> Vec<&str> {
            self.job.items.iter().map(|i| i.status.as_str()).collect()
        }
    }

    #[test]
    fn applying_results_twice_logs_once_and_leaves_saved_images_alone() {
        let mut rig = Rig::new(&["a", "b"]);
        let entries = || {
            vec![
                good("a"),
                json!({"metadata": {"key": "b"}, "error": {"code": 400, "message": "safety block"}}),
            ]
        };
        rig.apply(entries()).unwrap();
        assert_eq!(rig.statuses(), ["ok", "error"]);
        assert!(rig.job.collected_at.is_some());
        let rows = rig.rows();
        assert_eq!((rows.len(), rows[1].http_status), (2, 400));
        assert!((rows[0].cost_usd - COST).abs() < 1e-9);

        let a = rig.dir.path().join("out/a.png");
        std::fs::write(&a, b"edited").unwrap();
        rig.apply(entries()).unwrap();
        // A record lost after the ledger write must not bill again either.
        rig.job.items[0].status = "pending".into();
        rig.apply(entries()).unwrap();
        assert_eq!(rig.rows().len(), 2);
        assert!((rig.spent() - COST).abs() < 1e-9);
        assert_eq!(std::fs::read(&a).unwrap(), b"edited");
    }

    #[test]
    fn a_failed_write_keeps_the_image_logs_the_cost_and_can_be_collected_again() {
        let mut rig = Rig::new(&["a"]);
        let blocker = rig.dir.path().join("out");
        std::fs::write(&blocker, b"not a directory").unwrap();
        rig.apply(vec![good("a")]).unwrap();
        assert_eq!(rig.statuses(), ["unsaved"]);
        assert!(rig.job.collected_at.is_none(), "given up on a paid image");
        assert!((rig.spent() - COST).abs() < 1e-9);
        let kept = rig.job.items[0].saved_as.clone().unwrap();
        assert!(kept.is_file());

        std::fs::remove_file(&blocker).unwrap();
        rig.apply(vec![good("a")]).unwrap();
        assert_eq!(rig.statuses(), ["ok"]);
        assert!(rig.job.collected_at.is_some());
        assert!(blocker.join("a.png").is_file());
        assert_eq!(rig.rows().len(), 1);
    }

    #[test]
    fn refusals_cost_what_they_report_and_say_why() {
        let mut rig = Rig::new(&["a", "b", "c"]);
        rig.apply(vec![
            json!({"metadata": {"key": "a"}, "response": {
                "candidates": [{"finishReason": "IMAGE_SAFETY"}],
                "usageMetadata": {"promptTokenCount": 1000}}}),
            json!({"metadata": {"key": "b"}, "response": {
                "promptFeedback": {"blockReason": "PROHIBITED_CONTENT"}}}),
        ])
        .unwrap();
        assert_eq!(rig.statuses(), ["error", "error", "error"]);
        let rows = rig.rows();
        assert!((rows[0].cost_usd - 0.00075).abs() < 1e-9);
        assert_eq!(rows[1].cost_usd, 0.0);
        let why = |i: usize| rig.job.items[i].error.clone().unwrap();
        assert!(why(0).contains("IMAGE_SAFETY"));
        assert!(why(1).contains("PROHIBITED_CONTENT"));
        assert!(why(2).contains("missing"));
    }

    #[test]
    fn missing_usage_is_estimated_and_unknown_keys_never_take_another_items_place() {
        let mut rig = Rig::new(&["a"]);
        rig.apply(vec![good("stranger")]).unwrap();
        assert_eq!(rig.statuses(), ["error"]);
        assert!(rig.rows().is_empty());

        let mut rig = Rig::new(&["a"]);
        let mut e = good("a");
        e["response"]
            .as_object_mut()
            .unwrap()
            .remove("usageMetadata");
        rig.apply(vec![e]).unwrap();
        assert!((rig.spent() - 0.020).abs() < 1e-9);
        assert!(rig.rows()[0].estimated);
    }

    #[test]
    fn bytes_that_are_not_an_image_are_kept_and_not_retried_forever() {
        let mut rig = Rig::new(&["a"]);
        let mut e = good("a");
        e["response"]["candidates"][0]["content"]["parts"][1]["inlineData"]["data"] =
            json!("anVuaw==");
        rig.apply(vec![e]).unwrap();
        assert_eq!(rig.statuses(), ["error"]);
        assert!(rig.job.collected_at.is_some());
        assert!(rig.job.items[0].saved_as.as_ref().unwrap().is_file());
        assert!((rig.spent() - COST).abs() < 1e-9);
    }
}
