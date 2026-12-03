//! Submitting, polling, cancelling and recovering batches on the Gemini Batch API.

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde_json::{Value, json};
use std::time::Duration;

use super::job::{
    BatchJobItem, BatchJobRecord, BatchStats, DISCARDED, INTENT_PREFIX, SUBMITTING,
    is_failed_like_state, is_locked, is_terminal_state, load_all_jobs, load_job, lock_job,
    normalize_batch_name, remove_job, save_job_atomic, short_batch_id, validate_short_id,
};
use super::manifest::{BatchItemSpec, build_request, fingerprint, response_bytes, validate};
use crate::Ctx;
use crate::api::notify_board_refresh;
use crate::error::{Kind, coded};
use crate::guard::reserve;
use crate::http::{ApiClient, MAX_BATCH_RESPONSE_BYTES, MAX_CONTROL_RESPONSE_BYTES, SendError};
use crate::ledger::{LedgerEntry, State, append_ledger_entry};
use crate::store::unique_suffix;

const INLINE_REQUEST_LIMIT: usize = 18 * 1024 * 1024;
/// Inline results come back inside every status poll, so only small batches go inline.
const INLINE_RESPONSE_LIMIT: usize = 48 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default)]
pub struct SubmitOptions<'a> {
    pub display_name: Option<&'a str>,
    pub tag: Option<&'a str>,
    pub force_file_mode: bool,
    pub allow_paid: bool,
    pub overwrite: bool,
}

pub fn use_inline(items: &[BatchItemSpec], request_bytes: usize) -> bool {
    let response: usize = items.iter().map(|i| response_bytes(&i.image_size)).sum();
    request_bytes <= INLINE_REQUEST_LIMIT && response <= INLINE_RESPONSE_LIMIT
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

fn parse_error(root: &Value) -> Option<String> {
    let err_v = root
        .get("error")
        .or_else(|| root.pointer("/metadata/error"))
        .filter(|v| !v.is_null())?;
    err_v
        .get("message")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .or_else(|| Some(err_v.to_string()))
}

fn parse_state(root: &Value) -> String {
    let stated = root
        .pointer("/metadata/state")
        .or_else(|| root.get("state"))
        .and_then(|v| v.as_str());
    if let Some(s) = stated {
        return s.to_string();
    }
    let done = root.get("done").and_then(|v| v.as_bool()) == Some(true);
    match (done, parse_error(root)) {
        (true, Some(_)) => "BATCH_STATE_FAILED",
        (true, None) => "BATCH_STATE_SUCCEEDED",
        (false, _) => "BATCH_STATE_PENDING",
    }
    .to_string()
}

fn parse_name(root: &Value) -> Option<String> {
    root.get("name")
        .or_else(|| root.pointer("/metadata/name"))
        .and_then(|v| v.as_str())
        .map(short_batch_id)
        .filter(|id| validate_short_id(id).is_ok())
}

fn parse_display_name(root: &Value) -> Option<&str> {
    root.pointer("/metadata/displayName")
        .or_else(|| root.get("displayName"))
        .and_then(|v| v.as_str())
}

fn scrubbed_error(client: &ApiClient, root: &Value) -> Option<String> {
    parse_error(root).map(|e| client.scrub(&e))
}

/// Turn a submit record into the record of the batch the API created.
fn adopt(
    ctx: &Ctx,
    client: &ApiClient,
    intent: &BatchJobRecord,
    remote: &Value,
) -> Result<BatchJobRecord> {
    let dir = ctx.paths.batches_dir();
    let short_id = parse_name(remote)
        .ok_or_else(|| anyhow!("the API accepted the batch but its answer has no usable name"))?;
    let record = BatchJobRecord {
        batch_name: normalize_batch_name(&short_id),
        short_id,
        updated_at: Utc::now(),
        state: parse_state(remote),
        last_error: scrubbed_error(client, remote),
        stats: parse_stats(remote),
        ..intent.clone()
    };
    save_job_atomic(&dir, &record)
        .and_then(|()| remove_job(&dir, &intent.short_id))
        .with_context(|| format!("recording the new batch {}", record.short_id))?;
    Ok(record)
}

pub fn submit_batch(
    ctx: &Ctx,
    client: &ApiClient,
    items: &[BatchItemSpec],
    model: &str,
    opts: SubmitOptions<'_>,
) -> Result<BatchJobRecord> {
    let (spec, buy) = validate(items, model, opts.overwrite, opts.allow_paid)?;
    let dir = ctx.paths.batches_dir();
    let print = fingerprint(spec.id, items)?;
    if let Some(open) = load_all_jobs(&dir)
        .0
        .into_iter()
        .find(|j| j.state == SUBMITTING && j.fingerprint.as_deref() == Some(print.as_str()))
    {
        return Err(coded(
            Kind::Unknown,
            format!(
                "an earlier submit of this same batch ({}) has an unknown outcome and may have been bought. Run `tender batch recover {}` first.",
                open.short_id, open.short_id
            ),
        ));
    }

    let now = Utc::now();
    let suffix = unique_suffix();
    let base = match (opts.display_name, opts.tag) {
        (Some(n), _) => n.to_string(),
        (None, Some(t)) => format!("tender-{t}-{}", now.format("%Y%m%d-%H%M%S")),
        (None, None) => format!("tender-{}", now.format("%Y%m%d-%H%M%S")),
    };
    // The suffix is how `recover` recognizes this submit among the remote batches.
    let display = format!("{base}-{suffix}");

    let reqs = items
        .iter()
        .map(|i| Ok((i.key.clone(), build_request(i)?)))
        .collect::<Result<Vec<_>>>()?;
    let inlined: Vec<Value> = reqs
        .iter()
        .map(|(k, r)| json!({ "request": r, "metadata": { "key": k } }))
        .collect();
    let inline_json = serde_json::to_string(&json!({
        "batch": {
            "displayName": display,
            "inputConfig": { "requests": { "requests": inlined } }
        }
    }))?;

    let guard = reserve(ctx, &buy)?;
    notify_board_refresh(&ctx.paths);
    let inline = !opts.force_file_mode && use_inline(items, inline_json.len());
    let body = if inline {
        inline_json
    } else {
        let mut jsonl = String::new();
        for (k, r) in &reqs {
            jsonl.push_str(&serde_json::to_string(&json!({ "key": k, "request": r }))?);
            jsonl.push('\n');
        }
        let file_name = client.upload_jsonl(&display, jsonl.as_bytes())?;
        serde_json::to_string(&json!({
            "batch": { "displayName": display, "inputConfig": { "fileName": file_name } }
        }))?
    };

    // Creating a batch is not idempotent. Record the attempt first, so an answer that never
    // arrives leaves something to reconcile instead of an invitation to buy it twice.
    let intent_id = format!("{INTENT_PREFIX}{suffix}");
    let intent = BatchJobRecord {
        batch_name: String::new(),
        short_id: intent_id.clone(),
        model: spec.id.to_string(),
        display_name: display,
        tag: opts.tag.map(ToOwned::to_owned),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        state: SUBMITTING.to_string(),
        input_mode: if inline { "inline" } else { "file" }.to_string(),
        est_cost_usd: buy.est_usd,
        overwrite: opts.overwrite,
        fingerprint: Some(print),
        collected_at: None,
        last_error: None,
        stats: None,
        items: items.iter().map(|i| BatchJobItem::new(spec, i)).collect(),
    };
    // Held until the answer is in, so nobody mistakes a submit in progress for a lost one.
    let _submitting = lock_job(&dir, &intent_id)?;
    save_job_atomic(&dir, &intent)?;
    // Both counting for a moment is harmless, so a failure here is too.
    let _ = guard.release_estimate();

    let started = Utc::now();
    let sent = client.post_json(
        &format!("/v1beta/models/{}:batchGenerateContent", spec.id),
        &[],
        &body,
        MAX_CONTROL_RESPONSE_BYTES,
    );
    let unknown = |msg: &str| {
        let mut left = intent.clone();
        left.last_error = Some(msg.to_string());
        let _ = save_job_atomic(&dir, &left);
        notify_board_refresh(&ctx.paths);
        coded(
            Kind::Unknown,
            format!(
                "{msg}. The batch may have been created. Do not resubmit: run `tender batch recover {intent_id}`."
            ),
        )
    };
    let reply = match sent {
        Ok(r) => r,
        Err(SendError::NotSent(msg)) => {
            remove_job(&dir, &intent_id)?;
            bail!("{msg} (nothing was sent)");
        }
        Err(e @ SendError::Unknown { .. }) => return Err(unknown(e.msg())),
    };
    let now = Utc::now();

    if !reply.is_ok() {
        let err = client.status_error("batch submit", &reply);
        if reply.status >= 500 {
            return Err(unknown(&format!("{err:#}")));
        }
        remove_job(&dir, &intent_id)?;
        let detail = client.scrub(reply.body.trim());
        let _ = State::update(&ctx.paths.state_file(), &ctx.cfg, |s| {
            if reply.status == 402 {
                s.exhausted_402_at = Some(now);
            }
            s.last_error = Some(format!("HTTP {}: {detail}", reply.status));
        });
        let _ = append_ledger_entry(
            &ctx.paths.ledger_file(),
            &LedgerEntry {
                tag: opts.tag.map(ToOwned::to_owned),
                http_status: reply.status,
                error: Some(detail.chars().take(400).collect()),
                ..LedgerEntry::new(now, spec.id, "batch")
            },
        );
        notify_board_refresh(&ctx.paths);
        return Err(err);
    }

    let record = serde_json::from_str::<Value>(&reply.body)
        .context("parsing the batch submit response")
        .and_then(|v| adopt(ctx, client, &intent, &v))
        .map_err(|e| unknown(&format!("{e:#}")))?;
    let _ = State::update(&ctx.paths.state_file(), &ctx.cfg, |s| {
        s.last_api_call_at = Some(now);
        s.exhausted_402_at = s.exhausted_402_at.filter(|at| *at > started);
        s.last_error = None;
    });
    drop(guard);
    notify_board_refresh(&ctx.paths);
    Ok(record)
}

/// Latest remote state of one batch. The caller holds its lock.
pub(super) fn poll_locked(
    ctx: &Ctx,
    client: &ApiClient,
    id: &str,
) -> Result<(BatchJobRecord, Value)> {
    let short_id = short_batch_id(id);
    validate_short_id(&short_id)?;
    let dir = ctx.paths.batches_dir();
    let local = load_job(&dir, &short_id)?;
    if let Some(j) = &local
        && (j.state == SUBMITTING || j.short_id.starts_with(INTENT_PREFIX))
    {
        bail!(
            "{short_id} is a submit with an unknown outcome; run `tender batch recover {short_id}`"
        );
    }
    let batch_name = normalize_batch_name(&short_id);
    let reply = client.get(&format!("/v1beta/{batch_name}"), MAX_BATCH_RESPONSE_BYTES)?;
    let now = Utc::now();

    if reply.status == 404
        && let Some(mut job) = local.clone()
        && now - job.created_at > chrono::Duration::hours(1)
    {
        job.state = "BATCH_STATE_EXPIRED".to_string();
        job.updated_at = now;
        job.last_error = Some("the API no longer knows this batch (HTTP 404)".to_string());
        save_job_atomic(&dir, &job)?;
        notify_board_refresh(&ctx.paths);
        return Ok((job, Value::Null));
    }
    if !reply.is_ok() {
        return Err(client.status_error(&format!("checking {batch_name}"), &reply));
    }

    let parsed: Value = serde_json::from_str(&reply.body).context("parsing batch status JSON")?;
    let state = parse_state(&parsed);
    let last_error = scrubbed_error(client, &parsed);
    let stats = parse_stats(&parsed);
    let record = match local {
        Some(mut job) => {
            job.state = state;
            job.updated_at = now;
            job.last_error = last_error;
            job.stats = stats.or(job.stats);
            save_job_atomic(&dir, &job)?;
            notify_board_refresh(&ctx.paths);
            job
        }
        None => BatchJobRecord {
            model: parsed
                .pointer("/metadata/model")
                .or_else(|| parsed.get("model"))
                .and_then(|v| v.as_str())
                .map(|m| m.strip_prefix("models/").unwrap_or(m).to_string())
                .unwrap_or_default(),
            display_name: parse_display_name(&parsed).unwrap_or(&short_id).to_string(),
            batch_name,
            short_id,
            tag: None,
            created_at: now,
            updated_at: now,
            state,
            input_mode: "remote".to_string(),
            est_cost_usd: 0.0,
            overwrite: false,
            fingerprint: None,
            collected_at: None,
            last_error,
            stats,
            items: Vec::new(),
        },
    };
    Ok((record, parsed))
}

pub fn poll_batch(ctx: &Ctx, client: &ApiClient, id: &str) -> Result<BatchJobRecord> {
    let _lock = lock_job(&ctx.paths.batches_dir(), id)?;
    poll_locked(ctx, client, id).map(|(job, _)| job)
}

/// Ask the API to cancel, then report what it says happened. A batch that finished first keeps
/// its images.
pub fn cancel_batch(ctx: &Ctx, client: &ApiClient, id: &str) -> Result<BatchJobRecord> {
    let short_id = short_batch_id(id);
    let _lock = lock_job(&ctx.paths.batches_dir(), &short_id)?;
    let (before, _) = poll_locked(ctx, client, &short_id)?;
    if is_terminal_state(&before.state) {
        return Ok(before);
    }
    let reply = client
        .post_json(
            &format!("/v1beta/{}:cancel", before.batch_name),
            &[],
            "{}",
            MAX_CONTROL_RESPONSE_BYTES,
        )
        .map_err(|e| anyhow!(e.msg().to_string()))?;
    if !reply.is_ok() {
        return Err(client.status_error(&format!("cancelling {}", before.batch_name), &reply));
    }
    let mut job = before;
    for wait_ms in [0, 1500, 3000] {
        std::thread::sleep(Duration::from_millis(wait_ms));
        job = poll_locked(ctx, client, &short_id)?.0;
        if is_terminal_state(&job.state) {
            break;
        }
    }
    Ok(job)
}

/// Submits that ended without an answer, not ones still waiting for it.
pub fn unresolved_submits(ctx: &Ctx) -> Vec<BatchJobRecord> {
    load_all_jobs(&ctx.paths.batches_dir())
        .0
        .into_iter()
        .filter(|j| j.state == SUBMITTING && !is_locked(&ctx.paths.batches_dir(), &j.short_id))
        .collect()
}

#[derive(Debug)]
pub enum Recovery {
    /// The batch exists and is tracked again.
    Found(Box<BatchJobRecord>),
    /// The API lists no such batch.
    NotFound,
}

/// Find the batch an interrupted submit created, by its unique display name.
pub fn recover(ctx: &Ctx, client: &ApiClient, intent_id: &str) -> Result<Recovery> {
    let dir = ctx.paths.batches_dir();
    let _lock = lock_job(&dir, intent_id)?;
    let intent = load_job(&dir, intent_id)?
        .filter(|j| j.state == SUBMITTING)
        .with_context(|| format!("{intent_id} is not an unresolved submit"))?;
    let mut token = String::new();
    for _ in 0..40 {
        let page = if token.is_empty() {
            String::new()
        } else {
            format!("&pageToken={token}")
        };
        let reply = client.get(
            &format!("/v1beta/batches?pageSize=10{page}"),
            MAX_BATCH_RESPONSE_BYTES,
        )?;
        if !reply.is_ok() {
            return Err(client.status_error("listing batches", &reply));
        }
        let v: Value = serde_json::from_str(&reply.body).context("parsing the batch list")?;
        let listed = v
            .get("operations")
            .or_else(|| v.get("batches"))
            .and_then(|l| l.as_array())
            .map(Vec::as_slice)
            .unwrap_or_default();
        if let Some(hit) = listed
            .iter()
            .find(|b| parse_display_name(b) == Some(intent.display_name.as_str()))
        {
            let job = adopt(ctx, client, &intent, hit)?;
            notify_board_refresh(&ctx.paths);
            return Ok(Recovery::Found(Box::new(job)));
        }
        match v.get("nextPageToken").and_then(|t| t.as_str()) {
            Some(t)
                if !t.is_empty()
                    && t.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=' | '.')
                    }) =>
            {
                token = t.to_string();
            }
            Some(t) if !t.is_empty() => bail!("the batch list has an unusable page token"),
            _ => return Ok(Recovery::NotFound),
        }
    }
    bail!("the batch is not among the 400 most recent ones; check AI Studio")
}

/// Stop tracking a batch. Its estimate no longer counts against the deposit.
pub fn discard(ctx: &Ctx, id: &str, force: bool) -> Result<BatchJobRecord> {
    let dir = ctx.paths.batches_dir();
    let _lock = lock_job(&dir, id)?;
    let mut job = load_job(&dir, id)?.with_context(|| format!("no local record of batch {id}"))?;
    if job.collected_at.is_some() {
        bail!("batch {} is already collected", job.short_id);
    }
    let may_hold_images = !is_failed_like_state(&job.state);
    if may_hold_images && !force {
        bail!(
            "batch {} ({}) may hold paid images; pass --force to give them up",
            job.short_id,
            job.state
        );
    }
    job.state = DISCARDED.to_string();
    job.updated_at = Utc::now();
    save_job_atomic(&dir, &job)?;
    notify_board_refresh(&ctx.paths);
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_states_are_read_without_guessing_success() {
        let st = |v: Value| parse_state(&v);
        assert_eq!(
            st(json!({"metadata": {"state": "BATCH_STATE_RUNNING"}})),
            "BATCH_STATE_RUNNING"
        );
        assert_eq!(st(json!({"done": true})), "BATCH_STATE_SUCCEEDED");
        assert_eq!(
            st(json!({"done": true, "error": {"message": "no"}})),
            "BATCH_STATE_FAILED"
        );
        assert_eq!(st(json!({})), "BATCH_STATE_PENDING");
    }

    #[test]
    fn only_small_batches_go_inline() {
        let item = |size: &str| BatchItemSpec {
            key: "k".into(),
            prompt: "p".into(),
            out_path: "x.png".into(),
            aspect_ratio: "1:1".into(),
            image_size: size.into(),
            refs: vec![],
            tag: None,
        };
        assert!(use_inline(&vec![item("1K"); 10], 4096));
        assert!(!use_inline(&vec![item("1K"); 60], 4096));
        assert!(!use_inline(&vec![item("4K"); 3], 4096));
        assert!(!use_inline(&[item("1K")], INLINE_REQUEST_LIMIT + 1));
    }
}
