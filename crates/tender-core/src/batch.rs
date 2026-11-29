//! Async Gemini Batch API client (`:batchGenerateContent`), resumable Files API uploads,
//! persistent local batch tracking, and discounted (`batch`) ledger accounting.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::api::{
    MAX_BATCH_RESPONSE_BYTES, MAX_CONTROL_RESPONSE_BYTES, detect_mime, http_agent,
    notify_board_refresh, preflight_wallet_and_ultra, read_body_string, require_api_key,
    write_decoded_image,
};
use crate::config::Config;
use crate::ledger::{
    LedgerEntry, State, append_ledger_entry, count_active_markers, load_ledger, summarize_wallet,
};
use crate::models::{
    ImageModelSpec, UsageBreakdown, compute_cost_usd, resolve_model, validate_image_size,
};
use crate::paths;

const API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
const UPLOAD_FILES_URL: &str = "https://generativelanguage.googleapis.com/upload/v1beta/files";
const DOWNLOAD_BASE: &str = "https://generativelanguage.googleapis.com/download/v1beta";
const INLINE_LIMIT_BYTES: usize = 18 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct ManifestItem {
    pub prompt: String,
    pub out: PathBuf,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default, alias = "aspect_ratio")]
    pub aspect: Option<String>,
    #[serde(default, alias = "image_size")]
    pub size: Option<String>,
    #[serde(default)]
    pub refs: Vec<PathBuf>,
    #[serde(default)]
    pub tag: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BatchItemSpec {
    pub key: String,
    pub prompt: String,
    pub out_path: PathBuf,
    pub aspect_ratio: String,
    pub image_size: String,
    pub refs: Vec<PathBuf>,
    pub tag: Option<String>,
}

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
    pub status: String,
    pub cost_usd: f64,
    pub input_tokens: u64,
    pub image_output_tokens: u64,
    pub text_thought_tokens: u64,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collected_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<BatchStats>,
    pub items: Vec<BatchJobItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectItemResult {
    pub key: String,
    pub out_path: PathBuf,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<(u32, u32)>,
    pub bytes: usize,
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
    pub total_cost_usd: f64,
    pub wallet_spent_usd: f64,
    pub wallet_remaining_usd: f64,
    pub results: Vec<CollectItemResult>,
}

fn resolve_manifest_path(raw: &Path, base_dir: &Path) -> PathBuf {
    if let Some(s) = raw.to_str()
        && (s == "~" || s.starts_with("~/"))
    {
        return paths::expand_tilde(s);
    }
    if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        base_dir.join(raw)
    }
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

pub fn parse_manifest(
    raw: &str,
    base_dir: &Path,
    default_aspect: &str,
    default_size: &str,
    default_tag: Option<&str>,
) -> Result<Vec<BatchItemSpec>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("batch manifest is empty");
    }

    let manifest_items: Vec<ManifestItem> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).context("parsing JSON array batch manifest")?
    } else {
        let mut out = Vec::new();
        for (idx, line) in trimmed.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let item: ManifestItem = serde_json::from_str(line)
                .with_context(|| format!("parsing JSONL manifest line {}", idx + 1))?;
            out.push(item);
        }
        out
    };

    if manifest_items.is_empty() {
        bail!("batch manifest contains no items");
    }

    let mut seen_keys = HashSet::new();
    let mut specs = Vec::with_capacity(manifest_items.len());
    for (idx, item) in manifest_items.into_iter().enumerate() {
        if item.prompt.trim().is_empty() {
            bail!("manifest item {} has an empty prompt", idx + 1);
        }
        let key = item
            .key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| format!("item-{idx:03}"));
        if !seen_keys.insert(key.clone()) {
            bail!("duplicate key `{key}` in batch manifest");
        }
        let out_path = resolve_manifest_path(&item.out, base_dir);
        let refs = item
            .refs
            .into_iter()
            .map(|p| resolve_manifest_path(&p, base_dir))
            .collect();
        specs.push(BatchItemSpec {
            key,
            prompt: item.prompt,
            out_path,
            aspect_ratio: item.aspect.unwrap_or_else(|| default_aspect.to_string()),
            image_size: item.size.unwrap_or_else(|| default_size.to_string()),
            refs,
            tag: item.tag.or_else(|| default_tag.map(ToOwned::to_owned)),
        });
    }

    Ok(specs)
}

pub fn normalize_batch_name(id: &str) -> String {
    let trimmed = id.trim().trim_start_matches('/');
    if trimmed.starts_with("batches/") {
        trimmed.to_string()
    } else {
        format!("batches/{trimmed}")
    }
}

pub fn short_batch_id(name: &str) -> String {
    let trimmed = name.trim().trim_start_matches('/');
    trimmed
        .strip_prefix("batches/")
        .unwrap_or(trimmed)
        .to_string()
}

fn validate_short_id(short_id: &str) -> Result<()> {
    if short_id.is_empty()
        || short_id == "."
        || short_id == ".."
        || short_id.contains('/')
        || short_id.contains('\\')
    {
        bail!("invalid batch id `{short_id}`");
    }
    Ok(())
}

pub fn is_succeeded_state(state: &str) -> bool {
    state.ends_with("_SUCCEEDED")
}

pub fn is_failed_like_state(state: &str) -> bool {
    state.ends_with("_FAILED") || state.ends_with("_CANCELLED") || state.ends_with("_EXPIRED")
}

pub fn is_terminal_state(state: &str) -> bool {
    is_succeeded_state(state) || is_failed_like_state(state)
}

pub fn is_pending_state(state: &str) -> bool {
    state.is_empty()
        || state.ends_with("_PENDING")
        || state.ends_with("_RUNNING")
        || state.ends_with("_UNSPECIFIED")
}

pub fn save_job_atomic(dir: &Path, job: &BatchJobRecord) -> Result<()> {
    validate_short_id(&job.short_id)?;
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", job.short_id));
    let tmp = dir.join(format!("{}.json.tmp", job.short_id));
    let raw = serde_json::to_string_pretty(job)?;
    std::fs::write(&tmp, format!("{raw}\n"))?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn load_job(dir: &Path, id: &str) -> Result<BatchJobRecord> {
    let short_id = short_batch_id(id);
    validate_short_id(&short_id)?;
    let path = dir.join(format!("{short_id}.json"));
    let raw =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}

pub fn load_all_jobs(dir: &Path) -> Vec<BatchJobRecord> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut jobs = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&p)
            && let Ok(job) = serde_json::from_str::<BatchJobRecord>(&raw)
        {
            jobs.push(job);
        }
    }
    jobs.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    jobs
}

pub fn count_pending_batches(dir: &Path) -> usize {
    load_all_jobs(dir)
        .into_iter()
        .filter(|job| job.collected_at.is_none() && !is_failed_like_state(&job.state))
        .count()
}

pub fn estimate_item_batch_cost(spec: &ImageModelSpec, size: &str) -> f64 {
    let scale = match size {
        "2K" => 1.5,
        "4K" => 2.2,
        _ => 1.0,
    };
    spec.est_1k_batch_usd * scale
}

pub fn batch_preflight(
    items: &[BatchItemSpec],
    model: &str,
    allow_paid: bool,
    cfg: &Config,
) -> Result<(&'static ImageModelSpec, State, f64)> {
    if items.is_empty() {
        bail!("batch manifest is empty");
    }
    let spec = resolve_model(model)?;
    let mut est_cost = 0.0f64;

    for item in items {
        validate_image_size(spec, &item.image_size)?;
        for rpath in &item.refs {
            let raw = std::fs::read(rpath)
                .with_context(|| format!("reading reference image {}", rpath.display()))?;
            detect_mime(rpath, &raw)?;
        }
        est_cost += estimate_item_batch_cost(spec, &item.image_size);
    }

    let state = preflight_wallet_and_ultra(cfg, allow_paid)?;
    Ok((spec, state, est_cost))
}

pub fn build_generate_content_request(item: &BatchItemSpec) -> Result<Value> {
    let mut parts = vec![json!({ "text": item.prompt })];
    for rpath in &item.refs {
        let raw = std::fs::read(rpath)
            .with_context(|| format!("reading reference image {}", rpath.display()))?;
        let mime = detect_mime(rpath, &raw)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&raw);
        parts.push(json!({
            "inlineData": {
                "mimeType": mime,
                "data": encoded,
            }
        }));
    }

    Ok(json!({
        "contents": [{
            "role": "user",
            "parts": parts,
        }],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": {
                "aspectRatio": item.aspect_ratio,
                "imageSize": item.image_size,
            }
        }
    }))
}

fn upload_jsonl_file(
    agent: &ureq::Agent,
    api_key: &str,
    display_name: &str,
    jsonl_bytes: &[u8],
) -> Result<String> {
    let meta = serde_json::to_string(&json!({
        "file": {
            "displayName": format!("{display_name}.jsonl")
        }
    }))?;

    let mut start_resp = agent
        .post(UPLOAD_FILES_URL)
        .header("x-goog-api-key", api_key)
        .header("X-Goog-Upload-Protocol", "resumable")
        .header("X-Goog-Upload-Command", "start")
        .header(
            "X-Goog-Upload-Header-Content-Length",
            &jsonl_bytes.len().to_string(),
        )
        .header("X-Goog-Upload-Header-Content-Type", "application/jsonl")
        .header("Content-Type", "application/json")
        .send(meta)
        .context("starting Gemini Files API resumable upload")?;

    let start_status = start_resp.status().as_u16();
    if !(200..300).contains(&start_status) {
        let body = read_body_string(start_resp.body_mut(), MAX_CONTROL_RESPONSE_BYTES)?;
        bail!("Files API upload start failed (HTTP {start_status}): {body}");
    }

    let upload_url = start_resp
        .headers()
        .get("x-goog-upload-url")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| anyhow!("missing x-goog-upload-url header from Gemini Files API"))?
        .to_string();

    let mut fin_resp = agent
        .post(&upload_url)
        .header("X-Goog-Upload-Offset", "0")
        .header("X-Goog-Upload-Command", "upload, finalize")
        .header("Content-Type", "application/jsonl")
        .send(jsonl_bytes)
        .context("uploading batch JSONL to Gemini Files API")?;

    let fin_status = fin_resp.status().as_u16();
    let fin_body = read_body_string(fin_resp.body_mut(), MAX_CONTROL_RESPONSE_BYTES)?;
    if !(200..300).contains(&fin_status) {
        bail!("Files API upload finalize failed (HTTP {fin_status}): {fin_body}");
    }

    let parsed: Value =
        serde_json::from_str(&fin_body).context("parsing Gemini Files API upload response")?;
    let name = parsed
        .pointer("/file/name")
        .or_else(|| parsed.get("name"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("missing file name in Files API upload response"))?;

    if name.starts_with("files/") {
        Ok(name.to_string())
    } else {
        Ok(format!("files/{name}"))
    }
}

fn parse_stats(root: &Value) -> Option<BatchStats> {
    let stats_v = root
        .pointer("/metadata/batchStats")
        .or_else(|| root.get("batchStats"))?;
    let as_num = |k: &str| -> u64 {
        stats_v
            .get(k)
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(0)
    };
    Some(BatchStats {
        request_count: as_num("requestCount"),
        successful_request_count: as_num("successfulRequestCount"),
        failed_request_count: as_num("failedRequestCount"),
        pending_request_count: as_num("pendingRequestCount"),
    })
}

fn parse_remote_state(root: &Value) -> String {
    root.pointer("/metadata/state")
        .or_else(|| root.get("state"))
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| {
            if root.get("done").and_then(|v| v.as_bool()) == Some(true) {
                "BATCH_STATE_SUCCEEDED"
            } else {
                "BATCH_STATE_PENDING"
            }
        })
        .to_string()
}

fn parse_remote_error(root: &Value) -> Option<String> {
    let err_v = root
        .get("error")
        .or_else(|| root.pointer("/metadata/error"))?;
    if err_v.is_null() {
        return None;
    }
    err_v
        .get("message")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .or_else(|| Some(err_v.to_string()))
}

pub fn submit_batch(
    items: &[BatchItemSpec],
    model: &str,
    display_name: Option<&str>,
    tag: Option<&str>,
    force_file_mode: bool,
    allow_paid: bool,
    cfg: &Config,
) -> Result<BatchJobRecord> {
    let (spec, mut state, _) = batch_preflight(items, model, allow_paid, cfg)?;
    let api_key = require_api_key()?;
    let now = Utc::now();

    let default_display = tag
        .map(|t| format!("tender-{t}-{}", now.format("%Y%m%d-%H%M%S")))
        .unwrap_or_else(|| format!("tender-{}", now.format("%Y%m%d-%H%M%S")));
    let display = display_name.unwrap_or(&default_display).to_string();

    let mut reqs = Vec::with_capacity(items.len());
    for item in items {
        reqs.push((item.key.clone(), build_generate_content_request(item)?));
    }

    let inlined: Vec<Value> = reqs
        .iter()
        .map(|(k, r)| json!({ "request": r, "metadata": { "key": k } }))
        .collect();
    let inline_payload = json!({
        "batch": {
            "displayName": display,
            "inputConfig": {
                "requests": {
                    "requests": inlined
                }
            }
        }
    });
    let inline_json = serde_json::to_string(&inline_payload)?;

    let agent = http_agent(180);
    let (body_json, input_mode) = if !force_file_mode && inline_json.len() <= INLINE_LIMIT_BYTES {
        (inline_json, "inline".to_string())
    } else {
        let mut jsonl = String::new();
        for (k, r) in &reqs {
            jsonl.push_str(&serde_json::to_string(&json!({ "key": k, "request": r }))?);
            jsonl.push('\n');
        }
        let file_name = upload_jsonl_file(&agent, &api_key, &display, jsonl.as_bytes())?;
        let file_payload = json!({
            "batch": {
                "displayName": display,
                "inputConfig": {
                    "fileName": file_name
                }
            }
        });
        (serde_json::to_string(&file_payload)?, "file".to_string())
    };

    let url = format!("{API_BASE}/models/{}:batchGenerateContent", spec.id);
    let mut resp = agent
        .post(&url)
        .header("x-goog-api-key", &api_key)
        .header("Content-Type", "application/json")
        .send(body_json)
        .context("sending batchGenerateContent request")?;

    let status = resp.status().as_u16();
    let raw_body = read_body_string(resp.body_mut(), MAX_CONTROL_RESPONSE_BYTES)?;

    if !(200..300).contains(&status) {
        let err_summary = format!("HTTP {status}: {raw_body}");
        if status == 402 {
            state.exhausted_402_at = Some(now);
        }
        state.last_error = Some(err_summary.clone());
        let _ = state.save_atomic(&paths::state_file());
        let _ = append_ledger_entry(
            &paths::ledger_file(),
            &LedgerEntry {
                ts: now,
                model: spec.id.to_string(),
                service_tier: "batch".to_string(),
                aspect_ratio: items
                    .first()
                    .map(|i| i.aspect_ratio.clone())
                    .unwrap_or_else(|| "1:1".to_string()),
                image_size: items
                    .first()
                    .map(|i| i.image_size.clone())
                    .unwrap_or_else(|| "1K".to_string()),
                input_tokens: 0,
                image_output_tokens: 0,
                text_thought_tokens: 0,
                cost_usd: 0.0,
                tag: tag.map(ToOwned::to_owned),
                out_path: None,
                http_status: status,
                error: Some(raw_body.chars().take(400).collect()),
            },
        );
        notify_board_refresh();
        bail!("{err_summary}");
    }

    let parsed: Value =
        serde_json::from_str(&raw_body).context("parsing Gemini batchGenerateContent response")?;
    let batch_name = parsed
        .get("name")
        .or_else(|| parsed.pointer("/metadata/name"))
        .and_then(|v| v.as_str())
        .map(normalize_batch_name)
        .ok_or_else(|| anyhow!("missing batch `name` in response: {raw_body}"))?;
    let short_id = short_batch_id(&batch_name);
    let remote_state = parse_remote_state(&parsed);
    let stats = parse_stats(&parsed);

    let job_items = items
        .iter()
        .map(|item| BatchJobItem {
            key: item.key.clone(),
            out_path: item.out_path.clone(),
            aspect_ratio: item.aspect_ratio.clone(),
            image_size: item.image_size.clone(),
            tag: item.tag.clone(),
            prompt_preview: preview_prompt(&item.prompt),
            status: "pending".to_string(),
            cost_usd: 0.0,
            input_tokens: 0,
            image_output_tokens: 0,
            text_thought_tokens: 0,
            error: None,
        })
        .collect();

    let record = BatchJobRecord {
        batch_name,
        short_id,
        model: spec.id.to_string(),
        display_name: display,
        tag: tag.map(ToOwned::to_owned),
        created_at: now,
        updated_at: now,
        state: remote_state,
        input_mode,
        collected_at: None,
        last_error: parse_remote_error(&parsed),
        stats,
        items: job_items,
    };

    save_job_atomic(&paths::batches_dir(), &record)?;

    state.last_api_call_at = Some(now);
    state.exhausted_402_at = None;
    state.last_error = None;
    state.save_atomic(&paths::state_file())?;
    notify_board_refresh();

    Ok(record)
}

pub fn poll_batch(id: &str, _cfg: &Config) -> Result<(BatchJobRecord, Value)> {
    let api_key = require_api_key()?;
    let batch_name = normalize_batch_name(id);
    let short_id = short_batch_id(&batch_name);
    let url = format!("{API_BASE}/{batch_name}");

    let agent = http_agent(60);
    let mut resp = agent
        .get(&url)
        .header("x-goog-api-key", &api_key)
        .call()
        .with_context(|| format!("polling {batch_name}"))?;

    let status = resp.status().as_u16();
    let raw_body = read_body_string(resp.body_mut(), MAX_BATCH_RESPONSE_BYTES)?;
    if !(200..300).contains(&status) {
        bail!("GET {batch_name} failed (HTTP {status}): {raw_body}");
    }

    let parsed: Value = serde_json::from_str(&raw_body).context("parsing batch status JSON")?;
    let remote_state = parse_remote_state(&parsed);
    let remote_err = parse_remote_error(&parsed);
    let stats = parse_stats(&parsed);
    let now = Utc::now();

    let batches_dir = paths::batches_dir();
    let record = match load_job(&batches_dir, &short_id) {
        Ok(mut existing) => {
            existing.state = remote_state;
            existing.updated_at = now;
            existing.last_error = remote_err;
            if let Some(s) = stats {
                existing.stats = Some(s);
            }
            save_job_atomic(&batches_dir, &existing)?;
            notify_board_refresh();
            existing
        }
        Err(_) => {
            let model = parsed
                .pointer("/metadata/model")
                .or_else(|| parsed.get("model"))
                .and_then(|v| v.as_str())
                .map(|m| m.strip_prefix("models/").unwrap_or(m).to_string())
                .unwrap_or_default();
            let display_name = parsed
                .pointer("/metadata/displayName")
                .or_else(|| parsed.get("displayName"))
                .and_then(|v| v.as_str())
                .unwrap_or(&short_id)
                .to_string();
            BatchJobRecord {
                batch_name,
                short_id,
                model,
                display_name,
                tag: None,
                created_at: now,
                updated_at: now,
                state: remote_state,
                input_mode: "remote".to_string(),
                collected_at: None,
                last_error: remote_err,
                stats,
                items: Vec::new(),
            }
        }
    };

    Ok((record, parsed))
}

fn find_batch_output(root: &Value) -> Option<&Value> {
    root.pointer("/metadata/output")
        .or_else(|| root.get("response"))
        .or_else(|| root.get("output"))
        .or(Some(root))
}

pub fn extract_generate_content_image_b64(resp: &Value) -> Result<&str> {
    let candidates = resp
        .get("candidates")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("missing `candidates` array in GenerateContentResponse"))?;
    let parts = candidates
        .first()
        .and_then(|c| c.pointer("/content/parts"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            anyhow!("missing `candidates[0].content.parts` in GenerateContentResponse")
        })?;

    let mut last_data: Option<&str> = None;
    for part in parts {
        if part.get("thought").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let inline = part.get("inlineData").or_else(|| part.get("inline_data"));
        let Some(inline) = inline else {
            continue;
        };
        let mime = inline
            .get("mimeType")
            .or_else(|| inline.get("mime_type"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if mime.starts_with("image/")
            && let Some(data) = inline.get("data").and_then(|v| v.as_str())
            && !data.is_empty()
        {
            last_data = Some(data);
        }
    }

    last_data.ok_or_else(|| anyhow!("GenerateContentResponse contained no image output parts"))
}

fn download_responses_file(api_key: &str, file_name: &str) -> Result<Vec<Value>> {
    let normalized = file_name.trim().trim_start_matches('/');
    let path = if normalized.starts_with("files/") {
        normalized.to_string()
    } else {
        format!("files/{normalized}")
    };
    let url = format!("{DOWNLOAD_BASE}/{path}:download?alt=media");
    let agent = http_agent(180);
    let mut resp = agent
        .get(&url)
        .header("x-goog-api-key", api_key)
        .call()
        .with_context(|| format!("downloading batch responses from {path}"))?;

    let status = resp.status().as_u16();
    let raw_body = read_body_string(resp.body_mut(), MAX_BATCH_RESPONSE_BYTES)?;
    if !(200..300).contains(&status) {
        bail!("Files API download `{path}` failed (HTTP {status}): {raw_body}");
    }

    let mut lines = Vec::new();
    for (idx, line) in raw_body.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(trimmed)
            .with_context(|| format!("parsing batch output JSONL line {}", idx + 1))?;
        lines.push(v);
    }
    Ok(lines)
}

pub enum BatchOutputEntries {
    Inlined(Vec<Value>),
    FileLines(Vec<Value>),
}

pub fn extract_output_entries(root: &Value, api_key: Option<&str>) -> Result<BatchOutputEntries> {
    let out = find_batch_output(root)
        .ok_or_else(|| anyhow!("missing batch output container in response"))?;

    if let Some(arr) = out
        .pointer("/inlinedResponses/inlinedResponses")
        .and_then(|v| v.as_array())
    {
        return Ok(BatchOutputEntries::Inlined(arr.clone()));
    }

    if let Some(file_name) = out.get("responsesFile").and_then(|v| v.as_str()) {
        let key = api_key.ok_or_else(|| {
            anyhow!("API key required to download batch responsesFile `{file_name}`")
        })?;
        let lines = download_responses_file(key, file_name)?;
        return Ok(BatchOutputEntries::FileLines(lines));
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
        entry.get("key").and_then(|v| v.as_str())
    } else {
        entry.pointer("/metadata/key").and_then(|v| v.as_str())
    };
    if let Some(k) = key
        && let Some(idx) = job.items.iter().position(|item| item.key == k)
    {
        return Some(idx);
    }
    if pos < job.items.len() {
        Some(pos)
    } else {
        None
    }
}

pub fn apply_batch_results(
    job: &mut BatchJobRecord,
    spec: &ImageModelSpec,
    entries: &BatchOutputEntries,
    ledger_path: &Path,
    now: DateTime<Utc>,
) -> Result<(usize, usize, f64, Vec<CollectItemResult>)> {
    let (raw_list, is_file_line) = match entries {
        BatchOutputEntries::Inlined(v) => (v.as_slice(), false),
        BatchOutputEntries::FileLines(v) => (v.as_slice(), true),
    };

    let mut handled = vec![false; job.items.len()];
    let mut succeeded_count = 0usize;
    let mut failed_count = 0usize;
    let mut total_cost_usd = 0.0f64;
    let mut results = Vec::new();

    for (pos, entry) in raw_list.iter().enumerate() {
        let Some(idx) = match_item_index(job, entry, pos, is_file_line) else {
            continue;
        };
        if handled[idx] {
            continue;
        }
        handled[idx] = true;

        let item = &mut job.items[idx];
        let tag_label = item
            .tag
            .clone()
            .or_else(|| job.tag.clone())
            .unwrap_or_else(|| item.key.clone());

        if let Some(err_v) = entry.get("error").filter(|v| !v.is_null()) {
            let msg = err_v
                .get("message")
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| err_v.to_string());
            let code = err_v.get("code").and_then(|v| v.as_u64()).unwrap_or(500) as u16;
            item.status = "error".to_string();
            item.error = Some(msg.clone());
            append_ledger_entry(
                ledger_path,
                &LedgerEntry {
                    ts: now,
                    model: spec.id.to_string(),
                    service_tier: "batch".to_string(),
                    aspect_ratio: item.aspect_ratio.clone(),
                    image_size: item.image_size.clone(),
                    input_tokens: 0,
                    image_output_tokens: 0,
                    text_thought_tokens: 0,
                    cost_usd: 0.0,
                    tag: Some(tag_label),
                    out_path: Some(item.out_path.display().to_string()),
                    http_status: code,
                    error: Some(msg.chars().take(400).collect()),
                },
            )?;
            failed_count += 1;
            results.push(CollectItemResult {
                key: item.key.clone(),
                out_path: item.out_path.clone(),
                status: "error".to_string(),
                dimensions: None,
                bytes: 0,
                cost_usd: 0.0,
                error: Some(msg),
            });
            continue;
        }

        let resp_v = entry.get("response").unwrap_or(entry);
        let outcome = (|| -> Result<((u32, u32), usize, UsageBreakdown, f64)> {
            let b64 = extract_generate_content_image_b64(resp_v)?;
            let raw_img = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .context("decoding base64 image from batch item")?;
            let (dims, bytes) = write_decoded_image(&raw_img, &item.out_path)?;
            let usage = resp_v
                .get("usageMetadata")
                .or_else(|| resp_v.get("usage_metadata"))
                .map(UsageBreakdown::from_generate_content_usage)
                .unwrap_or_default();
            let cost = compute_cost_usd(spec, "batch", &usage);
            Ok((dims, bytes, usage, cost))
        })();

        match outcome {
            Ok((dims, bytes, usage, cost)) => {
                item.status = "ok".to_string();
                item.cost_usd = cost;
                item.input_tokens = usage.input_tokens;
                item.image_output_tokens = usage.image_output_tokens;
                item.text_thought_tokens = usage.text_thought_tokens;
                item.error = None;
                append_ledger_entry(
                    ledger_path,
                    &LedgerEntry {
                        ts: now,
                        model: spec.id.to_string(),
                        service_tier: "batch".to_string(),
                        aspect_ratio: item.aspect_ratio.clone(),
                        image_size: item.image_size.clone(),
                        input_tokens: usage.input_tokens,
                        image_output_tokens: usage.image_output_tokens,
                        text_thought_tokens: usage.text_thought_tokens,
                        cost_usd: cost,
                        tag: Some(tag_label),
                        out_path: Some(item.out_path.display().to_string()),
                        http_status: 200,
                        error: None,
                    },
                )?;
                succeeded_count += 1;
                total_cost_usd += cost;
                results.push(CollectItemResult {
                    key: item.key.clone(),
                    out_path: item.out_path.clone(),
                    status: "ok".to_string(),
                    dimensions: Some(dims),
                    bytes,
                    cost_usd: cost,
                    error: None,
                });
            }
            Err(e) => {
                let msg = format!("{e:#}");
                item.status = "error".to_string();
                item.error = Some(msg.clone());
                append_ledger_entry(
                    ledger_path,
                    &LedgerEntry {
                        ts: now,
                        model: spec.id.to_string(),
                        service_tier: "batch".to_string(),
                        aspect_ratio: item.aspect_ratio.clone(),
                        image_size: item.image_size.clone(),
                        input_tokens: 0,
                        image_output_tokens: 0,
                        text_thought_tokens: 0,
                        cost_usd: 0.0,
                        tag: Some(tag_label),
                        out_path: Some(item.out_path.display().to_string()),
                        http_status: 500,
                        error: Some(msg.chars().take(400).collect()),
                    },
                )?;
                failed_count += 1;
                results.push(CollectItemResult {
                    key: item.key.clone(),
                    out_path: item.out_path.clone(),
                    status: "error".to_string(),
                    dimensions: None,
                    bytes: 0,
                    cost_usd: 0.0,
                    error: Some(msg),
                });
            }
        }
    }

    for (idx, was_handled) in handled.into_iter().enumerate() {
        if !was_handled {
            let item = &mut job.items[idx];
            let msg = "missing response in batch output".to_string();
            item.status = "error".to_string();
            item.error = Some(msg.clone());
            failed_count += 1;
            results.push(CollectItemResult {
                key: item.key.clone(),
                out_path: item.out_path.clone(),
                status: "error".to_string(),
                dimensions: None,
                bytes: 0,
                cost_usd: 0.0,
                error: Some(msg),
            });
        }
    }

    Ok((succeeded_count, failed_count, total_cost_usd, results))
}

pub fn collect_batch(id: &str, cfg: &Config) -> Result<CollectSummary> {
    let batches_dir = paths::batches_dir();
    let existing = load_job(&batches_dir, id)?;
    let mut state = State::load(&paths::state_file(), cfg)?;

    if existing.collected_at.is_some() {
        let entries = load_ledger(&paths::ledger_file())?;
        let active =
            count_active_markers(&paths::active_dir()) + count_pending_batches(&batches_dir);
        let wallet = summarize_wallet(&state, &entries, cfg, Utc::now(), active);
        let succeeded_count = existing.items.iter().filter(|i| i.status == "ok").count();
        let failed_count = existing.items.iter().filter(|i| i.status != "ok").count();
        let total_cost_usd = existing.items.iter().map(|i| i.cost_usd).sum();
        let results = existing
            .items
            .iter()
            .map(|i| CollectItemResult {
                key: i.key.clone(),
                out_path: i.out_path.clone(),
                status: i.status.clone(),
                dimensions: None,
                bytes: 0,
                cost_usd: i.cost_usd,
                error: i.error.clone(),
            })
            .collect();
        return Ok(CollectSummary {
            batch_name: existing.batch_name,
            short_id: existing.short_id,
            model: existing.model,
            already_collected: true,
            succeeded_count,
            failed_count,
            total_cost_usd,
            wallet_spent_usd: wallet.spent_usd,
            wallet_remaining_usd: wallet.remaining_usd,
            results,
        });
    }

    let api_key = require_api_key()?;
    let (mut job, raw_resp) = poll_batch(&existing.short_id, cfg)?;
    if !is_succeeded_state(&job.state) {
        bail!(
            "batch {} is not ready to collect (state: {})",
            job.short_id,
            job.state
        );
    }

    let spec = resolve_model(&job.model)?;
    let entries = extract_output_entries(&raw_resp, Some(&api_key))?;
    let now = Utc::now();
    let ledger_path = paths::ledger_file();
    let (succeeded_count, failed_count, total_cost_usd, results) =
        apply_batch_results(&mut job, spec, &entries, &ledger_path, now)?;

    job.collected_at = Some(now);
    job.updated_at = now;
    save_job_atomic(&batches_dir, &job)?;

    state.last_api_call_at = Some(now);
    state.exhausted_402_at = None;
    state.save_atomic(&paths::state_file())?;

    let all_entries = load_ledger(&ledger_path)?;
    let active = count_active_markers(&paths::active_dir()) + count_pending_batches(&batches_dir);
    let wallet = summarize_wallet(&state, &all_entries, cfg, Utc::now(), active);
    notify_board_refresh();

    Ok(CollectSummary {
        batch_name: job.batch_name,
        short_id: job.short_id,
        model: job.model,
        already_collected: false,
        succeeded_count,
        failed_count,
        total_cost_usd,
        wallet_spent_usd: wallet.spent_usd,
        wallet_remaining_usd: wallet.remaining_usd,
        results,
    })
}

pub fn cancel_batch(id: &str, _cfg: &Config) -> Result<BatchJobRecord> {
    let api_key = require_api_key()?;
    let batch_name = normalize_batch_name(id);
    let short_id = short_batch_id(&batch_name);
    let url = format!("{API_BASE}/{batch_name}:cancel");

    let agent = http_agent(60);
    let mut resp = agent
        .post(&url)
        .header("x-goog-api-key", &api_key)
        .header("Content-Type", "application/json")
        .send("{}")
        .with_context(|| format!("cancelling {batch_name}"))?;

    let status = resp.status().as_u16();
    let raw_body = read_body_string(resp.body_mut(), MAX_CONTROL_RESPONSE_BYTES)?;
    if !(200..300).contains(&status) {
        bail!("cancel {batch_name} failed (HTTP {status}): {raw_body}");
    }

    let now = Utc::now();
    let batches_dir = paths::batches_dir();
    let record = match load_job(&batches_dir, &short_id) {
        Ok(mut existing) => {
            existing.state = "BATCH_STATE_CANCELLED".to_string();
            existing.updated_at = now;
            save_job_atomic(&batches_dir, &existing)?;
            notify_board_refresh();
            existing
        }
        Err(_) => BatchJobRecord {
            batch_name,
            short_id,
            model: String::new(),
            display_name: String::new(),
            tag: None,
            created_at: now,
            updated_at: now,
            state: "BATCH_STATE_CANCELLED".to_string(),
            input_mode: "remote".to_string(),
            collected_at: None,
            last_error: None,
            stats: None,
            items: Vec::new(),
        },
    };
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    fn tiny_png_b64() -> String {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(2, 2, Rgb([136, 192, 208]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
        base64::engine::general_purpose::STANDARD.encode(cursor.into_inner())
    }

    #[test]
    fn parses_jsonl_and_json_array_manifests_with_relative_paths() {
        let base = Path::new("/tmp/project/art");
        let jsonl = "\
# comment ignored
{\"prompt\":\"pixel sword\",\"out\":\"sprites/sword.png\"}
{\"key\":\"shield\",\"prompt\":\"wooden shield\",\"out\":\"/abs/shield.webp\",\"aspect\":\"4:3\",\"size\":\"2K\",\"tag\":\"gear\"}
";
        let items = parse_manifest(jsonl, base, "1:1", "1K", Some("icons")).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].key, "item-000");
        assert_eq!(
            items[0].out_path,
            Path::new("/tmp/project/art/sprites/sword.png")
        );
        assert_eq!(items[0].aspect_ratio, "1:1");
        assert_eq!(items[0].image_size, "1K");
        assert_eq!(items[0].tag.as_deref(), Some("icons"));

        assert_eq!(items[1].key, "shield");
        assert_eq!(items[1].out_path, Path::new("/abs/shield.webp"));
        assert_eq!(items[1].aspect_ratio, "4:3");
        assert_eq!(items[1].image_size, "2K");
        assert_eq!(items[1].tag.as_deref(), Some("gear"));

        let arr = r#"[{"prompt":"coin","out":"coin.png"}]"#;
        let arr_items = parse_manifest(arr, base, "1:1", "1K", None).unwrap();
        assert_eq!(arr_items.len(), 1);
        assert_eq!(arr_items[0].key, "item-000");

        let dup = "{\"key\":\"a\",\"prompt\":\"x\",\"out\":\"x.png\"}\n{\"key\":\"a\",\"prompt\":\"y\",\"out\":\"y.png\"}\n";
        assert!(parse_manifest(dup, base, "1:1", "1K", None).is_err());
        assert!(parse_manifest("   \n", base, "1:1", "1K", None).is_err());
    }

    #[test]
    fn builds_generate_content_request_with_image_config() {
        let tmp = std::env::temp_dir().join(format!("tender_req_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let ref_png = tmp.join("ref.png");
        let raw_png = base64::engine::general_purpose::STANDARD
            .decode(tiny_png_b64())
            .unwrap();
        std::fs::write(&ref_png, &raw_png).unwrap();

        let spec = BatchItemSpec {
            key: "k1".into(),
            prompt: "nordic lantern".into(),
            out_path: tmp.join("out.png"),
            aspect_ratio: "16:9".into(),
            image_size: "2K".into(),
            refs: vec![ref_png],
            tag: Some("props".into()),
        };

        let req = build_generate_content_request(&spec).unwrap();
        assert_eq!(req["contents"][0]["parts"][0]["text"], "nordic lantern");
        assert_eq!(
            req["contents"][0]["parts"][1]["inlineData"]["mimeType"],
            "image/png"
        );
        assert_eq!(req["generationConfig"]["responseModalities"][0], "IMAGE");
        assert_eq!(
            req["generationConfig"]["imageConfig"]["aspectRatio"],
            "16:9"
        );
        assert_eq!(req["generationConfig"]["imageConfig"]["imageSize"], "2K");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn extracts_non_thought_image_and_applies_batch_results_idempotently() {
        let tmp = std::env::temp_dir().join(format!("tender_collect_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let b64 = tiny_png_b64();
        let remote = json!({
            "name": "batches/test123",
            "metadata": {
                "state": "BATCH_STATE_SUCCEEDED",
                "output": {
                    "inlinedResponses": {
                        "inlinedResponses": [
                            {
                                "metadata": { "key": "a" },
                                "response": {
                                    "candidates": [{
                                        "content": {
                                            "parts": [
                                                { "thought": true, "inlineData": { "mimeType": "image/png", "data": "AAAA" } },
                                                { "inlineData": { "mimeType": "image/png", "data": b64 } }
                                            ]
                                        }
                                    }],
                                    "usageMetadata": {
                                        "promptTokenCount": 17,
                                        "candidatesTokenCount": 1317,
                                        "thoughtsTokenCount": 760,
                                        "candidatesTokensDetails": [
                                            { "modality": "IMAGE", "tokenCount": 1120 }
                                        ]
                                    }
                                }
                            },
                            {
                                "metadata": { "key": "b" },
                                "error": { "code": 400, "message": "safety block" }
                            }
                        ]
                    }
                }
            }
        });

        let entries = extract_output_entries(&remote, None).unwrap();
        let out_a = tmp.join("a.png");
        let out_b = tmp.join("b.png");
        let ledger_path = tmp.join("ledger.jsonl");
        let now = Utc::now();
        let mut job = BatchJobRecord {
            batch_name: "batches/test123".into(),
            short_id: "test123".into(),
            model: "gemini-nano-banana-2.1".into(),
            display_name: "demo".into(),
            tag: Some("set1".into()),
            created_at: now,
            updated_at: now,
            state: "BATCH_STATE_SUCCEEDED".into(),
            input_mode: "inline".into(),
            collected_at: None,
            last_error: None,
            stats: None,
            items: vec![
                BatchJobItem {
                    key: "a".into(),
                    out_path: out_a.clone(),
                    aspect_ratio: "1:1".into(),
                    image_size: "1K".into(),
                    tag: None,
                    prompt_preview: "a".into(),
                    status: "pending".into(),
                    cost_usd: 0.0,
                    input_tokens: 0,
                    image_output_tokens: 0,
                    text_thought_tokens: 0,
                    error: None,
                },
                BatchJobItem {
                    key: "b".into(),
                    out_path: out_b.clone(),
                    aspect_ratio: "1:1".into(),
                    image_size: "1K".into(),
                    tag: None,
                    prompt_preview: "b".into(),
                    status: "pending".into(),
                    cost_usd: 0.0,
                    input_tokens: 0,
                    image_output_tokens: 0,
                    text_thought_tokens: 0,
                    error: None,
                },
            ],
        };

        let spec = resolve_model("gemini-nano-banana-2.1").unwrap();
        let (ok, err, cost, results) =
            apply_batch_results(&mut job, spec, &entries, &ledger_path, now).unwrap();
        assert_eq!(ok, 1);
        assert_eq!(err, 1);
        assert!((cost - 0.0204015).abs() < 1e-9, "got {cost}");
        assert!(out_a.is_file());
        assert!(!out_b.exists());
        assert_eq!(results[0].dimensions, Some((2, 2)));
        assert_eq!(results[1].status, "error");

        let logged = load_ledger(&ledger_path).unwrap();
        assert_eq!(logged.len(), 2);
        assert_eq!(logged[0].service_tier, "batch");
        assert!((logged[0].cost_usd - 0.0204015).abs() < 1e-9);
        assert_eq!(logged[1].http_status, 400);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn counts_pending_and_uncollected_batches_accurately() {
        let tmp = std::env::temp_dir().join(format!("tender_cnt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let now = Utc::now();

        let mk = |id: &str, state: &str, collected: Option<DateTime<Utc>>| BatchJobRecord {
            batch_name: format!("batches/{id}"),
            short_id: id.into(),
            model: "gemini-nano-banana-2.1".into(),
            display_name: id.into(),
            tag: None,
            created_at: now,
            updated_at: now,
            state: state.into(),
            input_mode: "inline".into(),
            collected_at: collected,
            last_error: None,
            stats: None,
            items: Vec::new(),
        };

        save_job_atomic(&tmp, &mk("b1", "BATCH_STATE_RUNNING", None)).unwrap();
        save_job_atomic(&tmp, &mk("b2", "BATCH_STATE_SUCCEEDED", None)).unwrap();
        save_job_atomic(&tmp, &mk("b3", "BATCH_STATE_SUCCEEDED", Some(now))).unwrap();
        save_job_atomic(&tmp, &mk("b4", "BATCH_STATE_CANCELLED", None)).unwrap();
        save_job_atomic(&tmp, &mk("b5", "BATCH_STATE_FAILED", None)).unwrap();

        assert_eq!(count_pending_batches(&tmp), 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
