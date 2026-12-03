//! `tender gen`: one image.

use anyhow::Result;
use serde_json::json;
use std::path::PathBuf;
use tender_core::Ctx;
use tender_core::api::{GenRequest, generate, purchase, validate};
use tender_core::guard::{check, scan_antigravity_now};
use tender_core::http::ApiClient;

use crate::args::{Spec, usage};
use crate::broker::run_with_broker;
use crate::out::{note, say, say_json};

const SPEC: Spec = Spec {
    cmd: "gen",
    values: &[
        &["--prompt", "-p"],
        &["--out", "-o"],
        &["--model"],
        &["--ref"],
        &["--aspect", "--aspect-ratio"],
        &["--size", "--image-size"],
        &["--tag"],
    ],
    repeatable: &["--ref"],
    flags: &["--allow-paid", "--overwrite", "--dry-run", "--json"],
    max_positional: 1,
};

/// Whether the included-quota rule would let a paid call through, in words.
pub fn ultra_note(ctx: &Ctx, allow_paid: bool) -> String {
    let agy = scan_antigravity_now(ctx);
    if agy.on_cooldown {
        "open (Antigravity on cooldown)".to_string()
    } else if agy.remaining == 0 {
        "open (no included quota left by estimate)".to_string()
    } else if allow_paid {
        "open (--allow-paid)".to_string()
    } else {
        format!(
            "gated (~{} Ultra left; use image-generator or pass --allow-paid)",
            agy.remaining
        )
    }
}

pub fn run(rest: &[String]) -> Result<i32> {
    let a = SPEC.parse(rest)?;
    let ctx = Ctx::from_env()?;
    let prompt = match (a.value("--prompt"), a.positional.first()) {
        (Some(_), Some(p)) => {
            return Err(usage(format!(
                "unexpected argument `{p}`: the prompt is already given"
            )));
        }
        (Some(p), None) => p.to_string(),
        (None, Some(p)) if !p.trim().is_empty() => p.clone(),
        _ => return Err(usage("--prompt (or positional prompt) is required")),
    };
    let out = a
        .value("--out")
        .ok_or_else(|| usage("--out is required"))?
        .to_string();
    let dry_run = a.flag("--dry-run");
    let allow_paid = a.flag("--allow-paid");
    let as_json = a.flag("--json");
    let req = GenRequest {
        prompt,
        out_path: PathBuf::from(&out),
        model: a
            .value("--model")
            .unwrap_or(&ctx.cfg.default_model)
            .to_string(),
        refs: a.all("--ref").iter().map(PathBuf::from).collect(),
        aspect_ratio: a.value("--aspect").unwrap_or("1:1").to_string(),
        image_size: a.value("--size").unwrap_or("1K").to_string(),
        tag: a.value("--tag").map(ToOwned::to_owned),
        allow_paid: allow_paid || dry_run,
        overwrite: a.flag("--overwrite"),
    };
    let (spec, est) = validate(&req)?;
    check(&ctx, &purchase(&req, est))?;

    if dry_run {
        let ultra_guard = ultra_note(&ctx, allow_paid);
        if as_json {
            say_json(&json!({
                "dry_run": true,
                "model": spec.id,
                "aspect_ratio": req.aspect_ratio,
                "image_size": req.image_size,
                "out_path": req.out_path,
                "est_cost_usd": est,
                "ultra_guard": ultra_guard,
            }))?;
        } else {
            say!(
                "dry-run: 1 image via {} ({} {}, ~${est:.3} standard) -> {} [{ultra_guard}]",
                spec.id,
                req.image_size,
                req.aspect_ratio,
                req.out_path.display(),
            );
        }
        return Ok(0);
    }

    let tag_note = req
        .tag
        .as_deref()
        .map(|t| format!(" [{t}]"))
        .unwrap_or_default();
    let reason = format!(
        "Generate Nano Banana image ({}, ~${est:.3}){tag_note}",
        spec.id
    );
    let mut args = vec![
        "gen".to_string(),
        format!("--prompt={}", req.prompt),
        format!("--out={out}"),
        format!("--model={}", spec.id),
        format!("--aspect={}", req.aspect_ratio),
        format!("--size={}", req.image_size),
    ];
    args.extend(a.all("--ref").iter().map(|r| format!("--ref={r}")));
    args.extend(req.tag.iter().map(|t| format!("--tag={t}")));
    for flag in ["--allow-paid", "--overwrite", "--json"] {
        if a.flag(flag) {
            args.push(flag.to_string());
        }
    }
    if let Some(code) = run_with_broker(&args, &reason)? {
        return Ok(code);
    }

    let res = generate(&ctx, &ApiClient::from_env()?, &req)?;
    for w in &res.warnings {
        note!("warning: {w}");
    }
    if as_json {
        say_json(&res)?;
    } else {
        say!(
            "generated {} ({}x{}, {} bytes) via {} (${:.4}; wallet ${:.2} / ${:.2} left)",
            res.out_path.display(),
            res.dimensions.0,
            res.dimensions.1,
            res.bytes,
            res.model,
            res.cost_usd,
            res.wallet_remaining_usd,
            res.wallet_deposit_usd,
        );
    }
    Ok(0)
}
