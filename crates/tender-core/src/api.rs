//! Paid Gemini API Prepay image wrapper (`POST /v1beta/interactions`).
//! Reads ONLY `NANO_BANANA_API_KEY` (never `GEMINI_API_KEY`) and allows ONLY Nano Banana image models.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use chrono::Utc;
use image::GenericImageView;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::antigravity::{AntigravityStatus, TranscriptScanner};
use crate::batch::count_pending_batches;
use crate::config::Config;
use crate::ledger::{
    ActiveGuard, LedgerEntry, State, append_ledger_entry, count_active_markers, load_ledger,
    summarize_wallet,
};
use crate::models::{
    ImageModelSpec, UsageBreakdown, compute_cost_usd, resolve_model, validate_image_size,
};
use crate::paths;

const INTERACTIONS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/interactions";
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
    pub wallet_spent_usd: f64,
    pub wallet_remaining_usd: f64,
}

#[cfg(unix)]
pub fn notify_board_refresh() {
    use std::os::unix::net::UnixStream;
    if let Ok(mut sock) = UnixStream::connect(paths::board_socket()) {
        let _ = writeln!(sock, "{{\"cmd\":\"refresh\"}}");
    }
}

#[cfg(not(unix))]
pub fn notify_board_refresh() {}

pub fn scan_antigravity_now(cfg: &Config) -> AntigravityStatus {
    let brains = paths::discover_antigravity_brain_dirs(&cfg.antigravity_brain_dirs);
    let mut scanner = TranscriptScanner::default();
    scanner.scan(
        &brains,
        Utc::now(),
        cfg.antigravity_window_hours,
        cfg.antigravity_estimated_cap,
    )
}

pub fn check_ultra_guard(agy: &AntigravityStatus, allow_paid: bool) -> Result<()> {
    if !allow_paid && !agy.on_cooldown && agy.remaining > 0 {
        bail!(
            "Antigravity Ultra 5h quota still has ~{} / ~{} included generations available (not on cooldown). Use Antigravity's built-in image-generator subagent first until 429 reset, or pass --allow-paid to spend Gemini API Prepay intentionally (for example, from Claude Code).",
            agy.remaining,
            agy.estimated_cap
        );
    }
    Ok(())
}

pub(crate) fn preflight_wallet_and_ultra(cfg: &Config, allow_paid: bool) -> Result<State> {
    let state = State::load(&paths::state_file(), cfg)?;
    if state.api_locked {
        bail!("API is locked by tender (run `tender unlock` or middle-click the Waybar lamp)");
    }
    if state.exhausted_402_at.is_some() {
        bail!(
            "Gemini API Prepay balance exhausted (HTTP 402); add credits and run `tender topup <usd>` or `tender deposit <usd> --reset-spent`"
        );
    }

    let agy = scan_antigravity_now(cfg);
    check_ultra_guard(&agy, allow_paid)?;

    let entries = load_ledger(&paths::ledger_file())?;
    let active =
        count_active_markers(&paths::active_dir()) + count_pending_batches(&paths::batches_dir());
    let wallet = summarize_wallet(&state, &entries, cfg, Utc::now(), active);
    if wallet.spent_usd >= state.deposit_usd {
        bail!(
            "local Prepay deposit cap (${:.2} / ${:.2}) reached; run `tender topup <usd>` or `tender deposit <usd> --reset-spent`",
            wallet.spent_usd,
            state.deposit_usd
        );
    }

    Ok(state)
}

pub fn preflight_check(req: &GenRequest, cfg: &Config) -> Result<(&'static ImageModelSpec, State)> {
    let spec = resolve_model(&req.model)?;
    validate_image_size(spec, &req.image_size)?;
    let state = preflight_wallet_and_ultra(cfg, req.allow_paid)?;
    Ok((spec, state))
}

pub(crate) fn detect_mime(path: &Path, raw: &[u8]) -> Result<&'static str> {
    if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok("image/png");
    }
    if raw.starts_with(b"\xff\xd8\xff") {
        return Ok("image/jpeg");
    }
    if raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WEBP" {
        return Ok("image/webp");
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => Ok("image/png"),
        Some("jpg") | Some("jpeg") => Ok("image/jpeg"),
        Some("webp") => Ok("image/webp"),
        _ => bail!("unsupported reference image format: {}", path.display()),
    }
}

fn extract_last_image_b64(body: &serde_json::Value) -> Result<&str> {
    let steps = body
        .get("steps")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("missing `steps` array in Gemini Interactions response"))?;

    let mut last_data: Option<&str> = None;
    for step in steps {
        let Some(contents) = step.get("content").and_then(|v| v.as_array()) else {
            continue;
        };
        for item in contents {
            if item.get("type").and_then(|v| v.as_str()) == Some("image")
                && let Some(data) = item.get("data").and_then(|v| v.as_str())
                && !data.is_empty()
            {
                last_data = Some(data);
            }
        }
    }

    last_data.ok_or_else(|| anyhow!("Gemini response contained no image output blocks"))
}

pub(crate) fn require_api_key() -> Result<String> {
    let api_key = std::env::var("NANO_BANANA_API_KEY").map_err(|_| {
        anyhow!("NANO_BANANA_API_KEY is not set; run via `tender` (auto-wraps with `broker`)")
    })?;
    let trimmed = api_key.trim().to_string();
    if trimmed.is_empty() {
        bail!("NANO_BANANA_API_KEY is empty");
    }
    Ok(trimmed)
}

// ureq v3 defaults read_to_string() to a 10 MiB limit; raise limits explicitly by endpoint type.
pub(crate) const MAX_CONTROL_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_IMAGE_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_BATCH_RESPONSE_BYTES: u64 = 512 * 1024 * 1024;

pub(crate) fn http_agent(timeout_secs: u64) -> ureq::Agent {
    let agent_cfg = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .http_status_as_error(false)
        .build();
    agent_cfg.into()
}

pub(crate) fn read_body_string(body: &mut ureq::Body, max_bytes: u64) -> Result<String> {
    body.with_config()
        .limit(max_bytes)
        .read_to_string()
        .with_context(|| format!("reading HTTP response body (limit {max_bytes} bytes)"))
}

pub(crate) fn write_decoded_image(
    img_bytes: &[u8],
    out_path: &Path,
) -> Result<((u32, u32), usize)> {
    let decoded = image::load_from_memory(img_bytes).context("decoding returned image bytes")?;
    let dims = decoded.dimensions();

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let ext = out_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let final_bytes = if ext == "png" {
        decoded
            .save_with_format(out_path, image::ImageFormat::Png)
            .with_context(|| format!("writing PNG {}", out_path.display()))?;
        std::fs::metadata(out_path)
            .map(|m| m.len() as usize)
            .unwrap_or(img_bytes.len())
    } else if ext == "webp" {
        decoded
            .save_with_format(out_path, image::ImageFormat::WebP)
            .with_context(|| format!("writing WebP {}", out_path.display()))?;
        std::fs::metadata(out_path)
            .map(|m| m.len() as usize)
            .unwrap_or(img_bytes.len())
    } else {
        std::fs::write(out_path, img_bytes)
            .with_context(|| format!("writing {}", out_path.display()))?;
        img_bytes.len()
    };

    Ok((dims, final_bytes))
}

pub fn generate(req: &GenRequest, cfg: &Config) -> Result<GenResult> {
    let (spec, mut state) = preflight_check(req, cfg)?;
    let api_key = require_api_key()?;

    let mut inputs = vec![json!({
        "type": "text",
        "text": req.prompt,
    })];
    for rpath in &req.refs {
        let raw = std::fs::read(rpath)
            .with_context(|| format!("reading reference image {}", rpath.display()))?;
        let mime = detect_mime(rpath, &raw)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&raw);
        inputs.push(json!({
            "type": "image",
            "mime_type": mime,
            "data": encoded,
        }));
    }

    let payload = json!({
        "model": spec.id,
        "input": inputs,
        "response_format": {
            "type": "image",
            "mime_type": "image/jpeg",
            "aspect_ratio": req.aspect_ratio,
            "image_size": req.image_size,
        }
    });

    let _guard = ActiveGuard::acquire(&paths::active_dir())?;
    notify_board_refresh();

    let agent = http_agent(180);

    let body_json = serde_json::to_string(&payload).context("serializing request JSON")?;
    let mut resp = agent
        .post(INTERACTIONS_URL)
        .header("x-goog-api-key", &api_key)
        .header("Content-Type", "application/json")
        .header("Api-Revision", API_REVISION)
        .send(body_json)
        .context("sending request to Gemini Interactions API")?;

    let status = resp.status().as_u16();
    let raw_body = read_body_string(resp.body_mut(), MAX_IMAGE_RESPONSE_BYTES)?;
    let now = Utc::now();

    if status != 200 {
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
                service_tier: "standard".to_string(),
                aspect_ratio: req.aspect_ratio.clone(),
                image_size: req.image_size.clone(),
                input_tokens: 0,
                image_output_tokens: 0,
                text_thought_tokens: 0,
                cost_usd: 0.0,
                tag: req.tag.clone(),
                out_path: Some(req.out_path.display().to_string()),
                http_status: status,
                error: Some(raw_body.chars().take(400).collect()),
            },
        );
        drop(_guard);
        notify_board_refresh();
        bail!("{err_summary}");
    }

    let parsed: serde_json::Value =
        serde_json::from_str(&raw_body).context("parsing Gemini Interactions JSON")?;
    let b64 = extract_last_image_b64(&parsed)?;
    let img_bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .context("decoding base64 image")?;

    let (dims, final_bytes) = write_decoded_image(&img_bytes, &req.out_path)?;

    let service_tier = parsed
        .get("service_tier")
        .and_then(|v| v.as_str())
        .unwrap_or("standard")
        .to_string();
    let usage = parsed
        .get("usage")
        .map(UsageBreakdown::from_interactions_usage)
        .unwrap_or_default();
    let cost_usd = compute_cost_usd(spec, &service_tier, &usage);

    let entry = LedgerEntry {
        ts: now,
        model: spec.id.to_string(),
        service_tier: service_tier.clone(),
        aspect_ratio: req.aspect_ratio.clone(),
        image_size: req.image_size.clone(),
        input_tokens: usage.input_tokens,
        image_output_tokens: usage.image_output_tokens,
        text_thought_tokens: usage.text_thought_tokens,
        cost_usd,
        tag: req.tag.clone(),
        out_path: Some(req.out_path.display().to_string()),
        http_status: 200,
        error: None,
    };
    append_ledger_entry(&paths::ledger_file(), &entry)?;

    state.last_api_call_at = Some(now);
    state.exhausted_402_at = None;
    state.last_error = if cost_usd > cfg.max_single_call_usd {
        Some(format!(
            "single call cost ${cost_usd:.3} exceeded max_single_call_usd"
        ))
    } else {
        None
    };
    state.save_atomic(&paths::state_file())?;

    let all_entries = load_ledger(&paths::ledger_file())?;
    drop(_guard);
    let wallet = summarize_wallet(&state, &all_entries, cfg, Utc::now(), 0);
    notify_board_refresh();

    Ok(GenResult {
        out_path: req.out_path.clone(),
        model: spec.id.to_string(),
        service_tier,
        dimensions: dims,
        bytes: final_bytes,
        input_tokens: usage.input_tokens,
        image_output_tokens: usage.image_output_tokens,
        text_thought_tokens: usage.text_thought_tokens,
        cost_usd,
        wallet_spent_usd: wallet.spent_usd,
        wallet_remaining_usd: wallet.remaining_usd,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agy_with(remaining: u32, on_cooldown: bool) -> AntigravityStatus {
        AntigravityStatus {
            used: 107u32.saturating_sub(remaining),
            estimated_cap: 107,
            remaining,
            window_start: None,
            reset_at: None,
            on_cooldown,
            cooldown_model: None,
            last_429_at: None,
            scanned_files: 1,
        }
    }

    #[test]
    fn ultra_guard_enforces_cooldown_unless_allow_paid() {
        let has_ultra = agy_with(80, false);
        assert!(check_ultra_guard(&has_ultra, false).is_err());
        assert!(check_ultra_guard(&has_ultra, true).is_ok());

        let on_cd = agy_with(0, true);
        assert!(check_ultra_guard(&on_cd, false).is_ok());
        assert!(check_ultra_guard(&on_cd, true).is_ok());
    }

    #[test]
    fn read_body_string_exceeds_default_10mib_and_errors_over_limit() {
        let mut big_body = ureq::Body::builder().data(vec![b'a'; 11 * 1024 * 1024]);
        let s = read_body_string(&mut big_body, MAX_IMAGE_RESPONSE_BYTES)
            .expect("11 MiB body should succeed within 64 MiB limit");
        assert_eq!(s.len(), 11 * 1024 * 1024);

        let mut too_big = ureq::Body::builder().data(vec![b'b'; 1024]);
        assert!(read_body_string(&mut too_big, 512).is_err());
    }
}
