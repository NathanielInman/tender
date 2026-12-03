//! One paid image through the Gemini Interactions API (`POST /v1beta/interactions`).
//! Reads ONLY `NANO_BANANA_API_KEY` (never `GEMINI_API_KEY`) and allows ONLY Nano Banana image models.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

use crate::Ctx;
use crate::error::{Kind, coded};
use crate::guard::{Purchase, reserve};
use crate::http::{ApiClient, MAX_IMAGE_RESPONSE_BYTES, SendError};
use crate::image_out::{check_out_path, read_ref, rescue, write_image};
use crate::ledger::{LedgerEntry, State, append_ledger_entry};
use crate::models::{
    ImageModelSpec, UsageBreakdown, cost_or_estimate, estimate_cost_usd, resolve_model,
    validate_aspect_ratio, validate_image_size,
};
use crate::paths::Paths;
use crate::snapshot::{activity, load_wallet};

const INTERACTIONS_PATH: &str = "/v1beta/interactions";
const API_REVISION: &str = "2026-05-20";

#[derive(Debug, Clone)]
pub struct GenRequest {
    pub prompt: String,
    pub out_path: PathBuf,
    pub model: String,
    pub refs: Vec<PathBuf>,
    pub aspect_ratio: String,
    pub image_size: String,
    pub tag: Option<String>,
    pub allow_paid: bool,
    pub overwrite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenResult {
    pub out_path: PathBuf,
    pub model: String,
    pub service_tier: String,
    pub dimensions: (u32, u32),
    pub bytes: usize,
    pub input_tokens: u64,
    pub image_output_tokens: u64,
    pub text_thought_tokens: u64,
    pub cost_usd: f64,
    pub wallet_deposit_usd: f64,
    pub wallet_spent_usd: f64,
    pub wallet_remaining_usd: f64,
    /// Bookkeeping that failed after the image was bought and saved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[cfg(unix)]
pub fn notify_board_refresh(paths: &Paths) {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    if let Ok(mut sock) = UnixStream::connect(paths.board_socket()) {
        let _ = sock.set_write_timeout(Some(std::time::Duration::from_secs(1)));
        let _ = writeln!(sock, "{{\"cmd\":\"refresh\"}}");
    }
}

#[cfg(not(unix))]
pub fn notify_board_refresh(_paths: &Paths) {}

/// Everything that can be wrong with a request and checked for free.
pub fn validate(req: &GenRequest) -> Result<(&'static ImageModelSpec, f64)> {
    let spec = resolve_model(&req.model)?;
    validate_image_size(spec, &req.image_size)?;
    validate_aspect_ratio(&req.aspect_ratio)?;
    check_out_path(&req.out_path, req.overwrite)?;
    for r in &req.refs {
        read_ref(r)?;
    }
    let est = estimate_cost_usd(spec, "standard", &req.image_size, req.refs.len());
    Ok((spec, est))
}

pub fn purchase(req: &GenRequest, est: f64) -> Purchase {
    Purchase {
        est_usd: est,
        max_item_usd: est,
        allow_paid: req.allow_paid,
    }
}

fn steps(body: &Value) -> impl Iterator<Item = &Value> {
    body.get("steps")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("content").and_then(|v| v.as_array()))
        .flatten()
}

fn extract_last_image(body: &Value) -> Result<Vec<u8>> {
    let data = steps(body)
        .filter(|i| i.get("type").and_then(|v| v.as_str()) == Some("image"))
        .filter_map(|i| i.get("data").and_then(|v| v.as_str()))
        .filter(|d| !d.is_empty())
        .last();
    let Some(b64) = data else {
        let said: Vec<&str> = steps(body)
            .filter_map(|i| i.get("text").and_then(|v| v.as_str()))
            .collect();
        let why = if said.is_empty() {
            body.get("status")
                .and_then(|v| v.as_str())
                .map(|s| format!("status {s}"))
                .unwrap_or_else(|| "no reason given".into())
        } else {
            said.join(" ")
        };
        bail!("the model returned no image: {why}");
    };
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .context("decoding base64 image")
}

pub fn generate(ctx: &Ctx, client: &ApiClient, req: &GenRequest) -> Result<GenResult> {
    let (spec, est) = validate(req)?;
    let mut inputs = vec![json!({ "type": "text", "text": req.prompt })];
    for r in &req.refs {
        let (raw, mime) = read_ref(r)?;
        inputs.push(json!({
            "type": "image",
            "mime_type": mime,
            "data": base64::engine::general_purpose::STANDARD.encode(&raw),
        }));
    }
    let payload = serde_json::to_string(&json!({
        "model": spec.id,
        "input": inputs,
        "response_format": {
            "type": "image",
            "mime_type": "image/jpeg",
            "aspect_ratio": req.aspect_ratio,
            "image_size": req.image_size,
        }
    }))
    .context("serializing request JSON")?;
    if let Some(parent) = req.out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }

    let started = Utc::now();
    let guard = reserve(ctx, &purchase(req, est))?;
    notify_board_refresh(&ctx.paths);
    let sent = client.post_json(
        INTERACTIONS_PATH,
        &[("Api-Revision", API_REVISION)],
        &payload,
        MAX_IMAGE_RESPONSE_BYTES,
    );
    let now = Utc::now();
    let row = LedgerEntry {
        aspect_ratio: req.aspect_ratio.clone(),
        image_size: req.image_size.clone(),
        tag: req.tag.clone(),
        out_path: Some(req.out_path.display().to_string()),
        ..LedgerEntry::new(now, spec.id, "standard")
    };
    let finish = |row: &LedgerEntry, last_error: Option<String>| -> Vec<String> {
        let mut warnings = Vec::new();
        if let Err(e) = append_ledger_entry(&ctx.paths.ledger_file(), row) {
            warnings.push(format!(
                "${:.4} was spent but could not be logged: {e:#}",
                row.cost_usd
            ));
        }
        let saved = State::update(&ctx.paths.state_file(), &ctx.cfg, |s| {
            if row.http_status == 402 {
                s.exhausted_402_at = Some(now);
            } else if row.http_status == 200 {
                s.last_api_call_at = Some(now);
                // A 402 seen after this call started is newer than what it proves.
                s.exhausted_402_at = s.exhausted_402_at.filter(|at| *at > started);
            }
            s.last_error = last_error;
        });
        if let Err(e) = saved {
            warnings.push(format!("state was not updated: {e:#}"));
        }
        warnings
    };
    let join = |msg: String, warnings: Vec<String>| {
        std::iter::once(msg)
            .chain(warnings)
            .collect::<Vec<_>>()
            .join("; ")
    };

    let reply = match sent {
        Ok(r) => r,
        Err(SendError::NotSent(msg)) => {
            drop(guard);
            notify_board_refresh(&ctx.paths);
            bail!("{msg} (nothing was sent)");
        }
        Err(SendError::Unknown { status, msg }) => {
            let row = LedgerEntry {
                cost_usd: if status.is_none_or(|s| s == 200) {
                    est
                } else {
                    0.0
                },
                estimated: true,
                http_status: status.unwrap_or(0),
                error: Some(msg.clone()),
                ..row
            };
            let w = finish(&row, Some(msg.clone()));
            drop(guard);
            notify_board_refresh(&ctx.paths);
            return Err(coded(
                Kind::Unknown,
                join(
                    format!(
                        "{msg}. It may have been billed, so ~${:.3} was logged. Do not retry blindly.",
                        row.cost_usd
                    ),
                    w,
                ),
            ));
        }
    };

    if reply.status != 200 {
        let detail = client.scrub(reply.body.trim());
        let row = LedgerEntry {
            http_status: reply.status,
            error: Some(detail.chars().take(400).collect()),
            ..row
        };
        let err = client.status_error("image generation", &reply);
        let w = finish(&row, Some(format!("HTTP {}: {detail}", reply.status)));
        drop(guard);
        notify_board_refresh(&ctx.paths);
        return Err(if w.is_empty() {
            err
        } else {
            anyhow!(join(format!("{err:#}"), w))
        });
    }

    // From here it is paid for: log the cost before anything else can fail.
    let parsed: Value = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
    let service_tier = parsed
        .get("service_tier")
        .and_then(|v| v.as_str())
        .unwrap_or("standard")
        .to_string();
    let usage = parsed
        .get("usage")
        .map(UsageBreakdown::from_interactions_usage)
        .unwrap_or_default();
    let (cost_usd, estimated) = cost_or_estimate(spec, &service_tier, &usage, est);
    let image = if parsed.is_null() {
        Err(anyhow!("the API answered with something that is not JSON"))
    } else {
        extract_last_image(&parsed)
    };
    let problem = image
        .as_ref()
        .err()
        .map(|e| client.scrub(&format!("{e:#}")));
    let row = LedgerEntry {
        service_tier: service_tier.clone(),
        input_tokens: usage.input_tokens,
        image_output_tokens: usage.image_output_tokens,
        text_thought_tokens: usage.text_thought_tokens,
        cost_usd,
        estimated,
        error: problem.clone(),
        ..row
    };
    let over = (cost_usd > ctx.cfg.max_single_call_usd)
        .then(|| format!("single call cost ${cost_usd:.3} exceeded max_single_call_usd"));
    let mut warnings = finish(&row, problem.clone().or(over));
    drop(guard);
    notify_board_refresh(&ctx.paths);

    let raw = match image {
        Ok(raw) => raw,
        Err(_) => {
            let kept = if parsed.is_null() {
                rescue(
                    &ctx.paths.recovered_dir(),
                    &req.out_path,
                    reply.body.as_bytes(),
                )
                .map(|p| format!(" (response kept at {})", p.display()))
                .unwrap_or_default()
            } else {
                String::new()
            };
            return Err(coded(
                Kind::Partial,
                join(
                    format!(
                        "{}{kept}. It cost ${cost_usd:.4}; change the prompt before trying again.",
                        problem.unwrap_or_default()
                    ),
                    warnings,
                ),
            ));
        }
    };
    let written = match write_image(&raw, &req.out_path, req.overwrite) {
        Ok(w) => w,
        Err(e) => {
            let kept = match rescue(&ctx.paths.recovered_dir(), &req.out_path, &raw) {
                Ok(p) => format!(
                    "The paid image is at {}: use it instead of retrying.",
                    p.display()
                ),
                Err(e2) => format!("It could not be kept either: {e2:#}."),
            };
            return Err(coded(
                Kind::Partial,
                join(format!("{e:#}. It cost ${cost_usd:.4}. {kept}"), warnings),
            ));
        }
    };

    let wallet = State::load(&ctx.paths.state_file(), &ctx.cfg)
        .and_then(|s| load_wallet(ctx, &s, activity(&ctx.paths, now), now));
    let (deposit, spent, remaining) = match wallet {
        Ok((w, _)) => (w.deposit_usd, w.spent_usd, w.remaining_usd),
        Err(e) => {
            warnings.push(format!("wallet total unavailable: {e:#}"));
            (0.0, 0.0, 0.0)
        }
    };
    Ok(GenResult {
        out_path: written.path,
        model: spec.id.to_string(),
        service_tier,
        dimensions: written.dimensions,
        bytes: written.bytes,
        input_tokens: usage.input_tokens,
        image_output_tokens: usage.image_output_tokens,
        text_thought_tokens: usage.text_thought_tokens,
        cost_usd,
        wallet_deposit_usd: deposit,
        wallet_spent_usd: spent,
        wallet_remaining_usd: remaining,
        warnings,
    })
}
