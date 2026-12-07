//! Status, the kill switch, deposits, the ledger and `doctor`.

use anyhow::{Context, Result, bail};
use chrono::{Local, Utc};
use serde_json::json;
use std::process::{Command, Stdio};
use tender_core::Ctx;
use tender_core::antigravity::TranscriptScanner;
use tender_core::api::notify_board_refresh;
use tender_core::batch::job::{load_all_jobs, outstanding_jobs};
use tender_core::batch::remote::unresolved_submits;
use tender_core::config::MAX_DEPOSIT_USD;
use tender_core::lamp::{Lamp, batch_line, format_duration_hm, format_local_hhmm};
use tender_core::ledger::{Ledger, LedgerEntry, State, append_ledger_entry};
use tender_core::models::resolve_model;
use tender_core::snapshot::Snapshot;

use crate::args::{Parsed, Spec, none, usage};
use crate::out::{note, say, say_json};

pub fn status(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "status",
        values: &[],
        repeatable: &[],
        flags: &["--json"],
        max_positional: 0,
    }
    .parse(rest)?;
    let ctx = Ctx::from_env()?;
    let now = Utc::now();
    let snap = Snapshot::load(&ctx, &mut TranscriptScanner::default(), now)?;
    let (agy, state, wallet) = (&snap.agy, &snap.state, &snap.wallet);
    let act = &wallet.activity;
    let lamp = Lamp::build(&snap, &ctx.cfg, now);

    if a.flag("--json") {
        say_json(&json!({
            "lamp": lamp,
            "problems": snap.problems,
            "credits": snap.credits,
            "credit_problems": snap.credit_problems,
            "pending_batches": act.pending_batches(),
            "batches": {
                "running": act.batches_running,
                "ready": act.batches_ready,
                "unresolved": act.batches_unresolved,
                "stale": act.batches_stale,
                "unreadable": act.batches_unreadable,
            },
            "antigravity": {
                "used": agy.used,
                "estimated_cap": agy.estimated_cap,
                "remaining": agy.remaining,
                "on_cooldown": agy.on_cooldown,
                "cooldown_model": agy.cooldown_model,
                "window_start": agy.window_start,
                "reset_at": agy.reset_at,
                "scanned_files": agy.scanned_files,
            },
            "wallet": {
                "deposit_usd": wallet.deposit_usd,
                "spent_usd": wallet.spent_usd,
                "reserved_usd": act.reserved_usd,
                "remaining_usd": wallet.remaining_usd,
                "saturation_pct": wallet.saturation_pct,
                "calls_in_cycle": wallet.calls_in_cycle,
                "today_spent_usd": wallet.today_spent_usd,
                "today_calls": wallet.today_calls,
                "in_flight_count": act.in_flight,
                "api_active": wallet.api_active,
                "api_locked": wallet.api_locked,
                "exhausted_402": wallet.exhausted_402,
                "cycle_since": state.cycle_since,
                "last_api_call_at": state.last_api_call_at,
            }
        }))?;
        return Ok(i32::from(!snap.problems.is_empty()));
    }

    say!("Lamp: {} [{}]", lamp.text, lamp.class);
    match (agy.on_cooldown, agy.reset_at) {
        (true, Some(r)) => say!(
            "Antigravity 5h: 0 / ~{} left (ON RESET until {} / {} remaining; {} used, {} files)",
            agy.estimated_cap,
            format_local_hhmm(r),
            format_duration_hm((r - now).num_seconds()),
            agy.used,
            agy.scanned_files
        ),
        (false, Some(r)) => say!(
            "Antigravity 5h: ~{} / ~{} left ({} used; rolls at {} / {}; {} files)",
            agy.remaining,
            agy.estimated_cap,
            agy.used,
            format_local_hhmm(r),
            format_duration_hm((r - now).num_seconds()),
            agy.scanned_files
        ),
        _ => say!(
            "Antigravity 5h: ~{} / ~{} left (idle; {} files)",
            agy.remaining,
            agy.estimated_cap,
            agy.scanned_files
        ),
    }
    say!(
        "Gemini API Prepay: ${:.4} spent / ${:.2} deposit ({:.1}% saturated, ${:.2} left, {} calls)",
        wallet.spent_usd,
        wallet.deposit_usd,
        wallet.saturation_pct,
        wallet.remaining_usd,
        wallet.calls_in_cycle
    );
    say!(
        "API control: {} | today: ${:.4} ({} calls) | in flight: {} | reserved: ~${:.2}",
        if wallet.api_locked {
            "LOCKED"
        } else {
            "unlocked"
        },
        wallet.today_spent_usd,
        wallet.today_calls,
        act.in_flight,
        act.reserved_usd
    );
    if let Some(line) = batch_line(wallet) {
        say!("{line}");
    }
    if let Some(err) = &state.last_error {
        say!("Last error: {err}");
    }
    for line in crate::cmd_credits::status_lines(&snap.credits, now) {
        say!("{line}");
    }
    for p in &snap.problems {
        say!("PROBLEM: {p}");
    }
    for p in &snap.credit_problems {
        say!("PROBLEM: {p}");
    }
    Ok(i32::from(!snap.problems.is_empty()))
}

pub fn set_lock(cmd: &'static str, target: Option<bool>, rest: &[String]) -> Result<i32> {
    none(cmd, rest)?;
    let ctx = Ctx::from_env()?;
    let (state, ()) = State::update(&ctx.paths.state_file(), &ctx.cfg, |s| {
        s.api_locked = target.unwrap_or(!s.api_locked);
    })?;
    notify_board_refresh(&ctx.paths);
    say!(
        "API is now {}",
        if state.api_locked {
            "LOCKED"
        } else {
            "unlocked"
        }
    );
    Ok(0)
}

fn parse_usd(raw: &str) -> Result<f64> {
    let val: f64 = raw
        .trim_start_matches('$')
        .parse()
        .map_err(|_| usage(format!("invalid USD `{raw}`")))?;
    if !(0.0..=MAX_DEPOSIT_USD).contains(&val) {
        return Err(usage(format!(
            "USD amount must be between 0 and {MAX_DEPOSIT_USD}"
        )));
    }
    Ok(val)
}

fn one_amount(a: &Parsed, help: &str) -> Result<f64> {
    a.positional
        .first()
        .ok_or_else(|| usage(help.to_string()))
        .and_then(|raw| parse_usd(raw))
}

pub fn deposit(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "deposit",
        values: &[],
        repeatable: &[],
        flags: &["--reset-spent"],
        max_positional: 1,
    }
    .parse(rest)?;
    let usd = one_amount(&a, "usage: tender deposit <usd> [--reset-spent]")?;
    let reset = a.flag("--reset-spent");
    let ctx = Ctx::from_env()?;
    let (state, ()) = State::update(&ctx.paths.state_file(), &ctx.cfg, |s| {
        s.deposit_usd = usd;
        s.exhausted_402_at = None;
        if reset {
            s.cycle_since = Some(Utc::now());
            s.last_error = None;
        }
    })?;
    notify_board_refresh(&ctx.paths);
    say!(
        "deposit set to ${:.2}{}",
        state.deposit_usd,
        if reset { " (new cycle started)" } else { "" }
    );
    Ok(0)
}

pub fn topup(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "topup",
        values: &[],
        repeatable: &[],
        flags: &[],
        max_positional: 1,
    }
    .parse(rest)?;
    let add = one_amount(&a, "usage: tender topup <usd>")?;
    if add <= 0.0 {
        return Err(usage("topup amount must be greater than zero"));
    }
    let ctx = Ctx::from_env()?;
    let (state, ()) = State::update(&ctx.paths.state_file(), &ctx.cfg, |s| {
        s.deposit_usd += add;
        s.exhausted_402_at = None;
        s.last_error = None;
    })?;
    notify_board_refresh(&ctx.paths);
    say!(
        "topped up +${add:.2} -> deposit limit now ${:.2}",
        state.deposit_usd
    );
    Ok(0)
}

pub fn record_spend(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "record-spend",
        values: &[
            &["--model"],
            &["--tag"],
            &["--tokens-in"],
            &["--tokens-img"],
            &["--tokens-txt"],
            &["--tier"],
            &["--aspect"],
            &["--size"],
        ],
        repeatable: &[],
        flags: &["--mark-active"],
        max_positional: 1,
    }
    .parse(rest)?;
    let cost_usd = one_amount(&a, "usage: tender record-spend <usd> --model <id>")?;
    let ctx = Ctx::from_env()?;
    let spec = resolve_model(a.value("--model").unwrap_or(&ctx.cfg.default_model))?;
    let tier = a.value("--tier").unwrap_or("standard");
    if !matches!(tier, "standard" | "batch") {
        return Err(usage("--tier must be standard or batch"));
    }
    let now = Utc::now();
    append_ledger_entry(
        &ctx.paths.ledger_file(),
        &LedgerEntry {
            aspect_ratio: a.value("--aspect").unwrap_or("1:1").to_string(),
            image_size: a.value("--size").unwrap_or("1K").to_string(),
            input_tokens: a.number("--tokens-in")?.unwrap_or(0),
            image_output_tokens: a.number("--tokens-img")?.unwrap_or(0),
            text_thought_tokens: a.number("--tokens-txt")?.unwrap_or(0),
            cost_usd,
            tag: a.value("--tag").map(ToOwned::to_owned),
            ..LedgerEntry::new(now, spec.id, tier)
        },
    )?;
    if a.flag("--mark-active") {
        State::update(&ctx.paths.state_file(), &ctx.cfg, |s| {
            s.last_api_call_at = Some(now);
        })?;
    }
    notify_board_refresh(&ctx.paths);
    say!(
        "recorded ${cost_usd:.4} ({}) in {}",
        spec.id,
        ctx.paths.ledger_file().display()
    );
    Ok(0)
}

pub fn ledger(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "ledger",
        values: &[&["--limit"]],
        repeatable: &[],
        flags: &["--all", "--json", "--repair"],
        max_positional: 0,
    }
    .parse(rest)?;
    let limit = a.number("--limit")?.unwrap_or(15usize);
    let ctx = Ctx::from_env()?;
    let path = ctx.paths.ledger_file();
    if a.flag("--repair") {
        match Ledger::repair(&path)? {
            Some((kept, n)) => say!(
                "dropped {n} unreadable line(s); the original is at {}. If any was a paid call, add it with `tender record-spend`.",
                kept.display()
            ),
            None => say!("nothing to repair"),
        }
        notify_board_refresh(&ctx.paths);
        return Ok(0);
    }
    let state = State::load(&ctx.paths.state_file(), &ctx.cfg)?;
    let led = Ledger::load(&path)?;
    for n in &led.bad_lines {
        note!("error: {} line {n} is unreadable", path.display());
    }
    let mut rows: Vec<LedgerEntry> = led
        .entries
        .into_iter()
        .filter(|e| a.flag("--all") || state.cycle_since.is_none_or(|s| e.ts >= s))
        .collect();
    rows.reverse();
    rows.truncate(limit);
    if a.flag("--json") {
        say_json(&rows)?;
    } else if rows.is_empty() {
        say!("no ledger entries yet ({})", path.display());
    }
    if !a.flag("--json") {
        for e in &rows {
            say!(
                "{} | {} | {} | {} | {}${:.4} | http={} | {}",
                e.ts.with_timezone(&Local).format("%Y-%m-%d %H:%M"),
                e.model,
                e.image_size,
                e.service_tier,
                if e.estimated { "~" } else { "" },
                e.cost_usd,
                e.http_status,
                e.tag.as_deref().unwrap_or("-")
            );
        }
    }
    Ok(i32::from(!led.bad_lines.is_empty()))
}

pub fn open_billing(rest: &[String]) -> Result<i32> {
    none("open-billing", rest)?;
    let ctx = Ctx::from_env()?;
    let url = &ctx.cfg.billing_url;
    if !url.starts_with("https://") {
        bail!("billing_url must start with https://");
    }
    let mut cmd = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(target_os = "windows") {
        Command::new("explorer")
    } else {
        Command::new("xdg-open")
    };
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("opening {url}"))?;
    say!("opened {url}");
    Ok(0)
}

fn broker_has_key() -> Result<bool> {
    let out = Command::new("broker")
        .args(["ls", "--json"])
        .output()
        .context("broker is not available")?;
    if !out.status.success() {
        bail!("`broker ls --json` exited with {}", out.status);
    }
    let list: Vec<serde_json::Value> =
        serde_json::from_slice(&out.stdout).context("reading `broker ls --json`")?;
    Ok(list
        .iter()
        .any(|v| v.get("name").and_then(|n| n.as_str()) == Some("NANO_BANANA_API_KEY")))
}

pub fn doctor(rest: &[String]) -> Result<i32> {
    none("doctor", rest)?;
    let ctx = Ctx::from_env()?;
    let mut failures = 0u32;
    let mut line = |ok: bool, label: &str, text: String| {
        failures += u32::from(!ok);
        say!("{label:<8}{}{text}", if ok { "" } else { "PROBLEM: " });
    };
    let p = &ctx.paths;

    line(
        true,
        "config:",
        format!(
            "{} ({})",
            p.config_file().display(),
            if p.config_file().exists() {
                "valid"
            } else {
                "using defaults"
            }
        ),
    );
    match State::load(&p.state_file(), &ctx.cfg) {
        Ok(s) => line(
            true,
            "state:",
            format!(
                "{} ({}, deposit ${:.2})",
                p.state_file().display(),
                if p.state_file().exists() {
                    "valid"
                } else {
                    "not created yet"
                },
                s.deposit_usd
            ),
        ),
        Err(e) => line(false, "state:", format!("{e:#}")),
    }
    match Ledger::load(&p.ledger_file()) {
        Ok(l) if l.bad_lines.is_empty() => line(
            true,
            "ledger:",
            format!("{} ({} rows)", p.ledger_file().display(), l.entries.len()),
        ),
        Ok(l) => line(
            false,
            "ledger:",
            format!(
                "unreadable lines {:?}; run `tender ledger --repair`",
                l.bad_lines
            ),
        ),
        Err(e) => line(false, "ledger:", format!("{e:#}")),
    }
    let (jobs, bad) = load_all_jobs(&p.batches_dir());
    let lost = unresolved_submits(&ctx);
    if bad.is_empty() && lost.is_empty() {
        let open = outstanding_jobs(&p.batches_dir()).len();
        line(
            true,
            "batches:",
            format!(" {} tracked, {open} outstanding", jobs.len()),
        );
    }
    for b in &bad {
        line(
            false,
            "batches:",
            format!(" unreadable record {}; fix it or move it away", b.display()),
        );
    }
    for j in &lost {
        line(
            false,
            "batches:",
            format!(
                " {} has an unknown outcome; run `tender batch recover {}`",
                j.short_id, j.short_id
            ),
        );
    }

    let brains = p.brain_dirs(&ctx.cfg.antigravity_brain_dirs);
    let missing: Vec<_> = brains.iter().filter(|d| !d.is_dir()).collect();
    if brains.is_empty() {
        line(
            false,
            "brains:",
            "none found (checked ~/.t3/userdata/providers/antigravity/*/antigravity-acp/brain and ~/.gemini/antigravity/brain)"
                .into(),
        );
    } else if !missing.is_empty() {
        line(false, "brains:", format!("not a directory: {missing:?}"));
    } else {
        let st = TranscriptScanner::default().scan(
            &brains,
            Utc::now(),
            ctx.cfg.antigravity_window_hours,
            ctx.cfg.antigravity_estimated_cap,
        );
        line(
            true,
            "brains:",
            format!(
                "{} dir(s), {} recent transcript(s), used={}/~{}",
                brains.len(),
                st.scanned_files,
                st.used,
                st.estimated_cap
            ),
        );
    }

    match broker_has_key() {
        Ok(true) => line(true, "broker:", "NANO_BANANA_API_KEY present".into()),
        Ok(false) => line(false, "broker:", "NANO_BANANA_API_KEY is missing".into()),
        Err(e) => line(false, "broker:", format!("{e:#}")),
    }
    let (credit_views, _, credit_problems) = tender_core::snapshot::load_credits(&ctx, Utc::now());
    for p in &credit_problems {
        line(false, "credits:", format!(" {p}"));
    }
    let listed = crate::broker::secrets().unwrap_or_default();
    for v in &credit_views {
        let reach = match tender_core::credits::key_env(&v.reader) {
            Some(env) if listed.iter().any(|(n, _)| n == env) => format!("read with {env}"),
            Some(env) => {
                line(
                    false,
                    "credits:",
                    format!(" {}: broker has no {env}", v.key),
                );
                continue;
            }
            None => "reported with `tender credits set`".into(),
        };
        let day = match v.reset_source {
            tender_core::credits::ResetSource::Unknown => "reset day not set".to_string(),
            s => format!("resets {:?}", s).to_lowercase(),
        };
        line(true, "credits:", format!(" {} ({reach}, {day})", v.key));
    }

    #[cfg(target_os = "linux")]
    match crate::cmd_bar::board_exe() {
        Some(p) => line(true, "board:", p.display().to_string()),
        None => line(
            false,
            "board:",
            "tender-board is not next to the tender executable".into(),
        ),
    }

    if failures > 0 {
        bail!("doctor found {failures} issue(s)");
    }
    Ok(0)
}
