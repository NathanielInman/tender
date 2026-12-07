//! `tender credits`: monthly credit services (ElevenLabs, Suno, Meshy and the like).

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::process::{Command, Stdio};
use tender_core::Ctx;
use tender_core::config::CreditConfig;
use tender_core::credits::{
    CreditsState, Reading, ServiceView, Source, Spend, append_spend, format_when, key_env,
    read_live, thousands,
};
use tender_core::snapshot::load_credits;

use crate::args::{Spec, usage};
use crate::broker;
use crate::out::{note, say, say_json};

pub fn run(rest: &[String]) -> Result<i32> {
    let (sub, args) = match rest.first() {
        Some(s) if !s.starts_with('-') => (s.as_str(), &rest[1..]),
        _ => ("list", rest),
    };
    match sub {
        "list" => list(args),
        "read" => read(args),
        "set" => set(args),
        "spend" => spend(args),
        "open" => open(args),
        other => Err(usage(format!(
            "unknown `tender credits {other}` (list, read, set, spend, open)"
        ))),
    }
}

fn service<'a>(ctx: &'a Ctx, key: &str) -> Result<&'a CreditConfig> {
    ctx.cfg.credits.get(key).ok_or_else(|| {
        let known: Vec<&str> = ctx.cfg.credits.keys().map(String::as_str).collect();
        usage(if known.is_empty() {
            format!("no [credits.{key}] in config.toml (no credit services are configured)")
        } else {
            format!(
                "no [credits.{key}] in config.toml (configured: {})",
                known.join(", ")
            )
        })
    })
}

/// The extra lines a view earns beyond its summary.
fn notes(v: &ServiceView) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = v.refilled_early {
        out.push(format!("refilled early, {}", format_when(t)));
    }
    if let Some(t) = v.overdue_since {
        out.push(format!(
            "refill overdue: expected {}, a later reading still showed the old balance",
            format_when(t)
        ));
    }
    if let (Some(p), Some(end)) = (v.pace_per_day, v.projected_at_reset) {
        out.push(if end >= 0 {
            format!(
                "{}/day this week, ~{} left at the reset",
                thousands(p.round() as u64),
                thousands(end as u64)
            )
        } else {
            format!(
                "{}/day this week runs out before the reset",
                thousands(p.round() as u64)
            )
        });
    }
    if let Some(s) = &v.suggestion {
        out.push(s.clone());
    }
    out
}

fn list(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "credits list",
        values: &[],
        repeatable: &[],
        flags: &["--json"],
        max_positional: 0,
    }
    .parse(rest)?;
    let ctx = Ctx::from_env()?;
    let now = Utc::now();
    let (views, _, problems) = load_credits(&ctx, now);
    if a.flag("--json") {
        say_json(&json!({ "services": views, "problems": problems }))?;
        return Ok(i32::from(!problems.is_empty()));
    }
    if views.is_empty() {
        say!("No credit services configured. Add [credits.<name>] tables to config.toml.");
    }
    for v in &views {
        say!("{}", v.summary(now));
        for n in notes(v) {
            say!("  {n}");
        }
    }
    for p in &problems {
        say!("PROBLEM: {p}");
    }
    Ok(i32::from(!problems.is_empty()))
}

fn print_reading(ctx: &Ctx, key: &str, refilled: bool, now: DateTime<Utc>) {
    let (views, _, _) = load_credits(ctx, now);
    if let Some(v) = views.iter().find(|v| v.key == key) {
        say!("{}", v.summary(now));
        if refilled {
            say!("  refill seen since the last reading");
        }
        for n in notes(v) {
            say!("  {n}");
        }
    }
}

fn read(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "credits read",
        values: &[],
        repeatable: &[],
        flags: &["--if-granted", "--quiet"],
        max_positional: 16,
    }
    .parse(rest)?;
    let ctx = Ctx::from_env()?;
    let quiet = a.flag("--quiet");
    let targets: Vec<(String, &'static str)> = if a.positional.is_empty() {
        ctx.cfg
            .credits
            .iter()
            .filter_map(|(k, c)| key_env(c.reader(k)).map(|e| (k.clone(), e)))
            .collect()
    } else {
        a.positional
            .iter()
            .map(|k| {
                let c = service(&ctx, k)?;
                let env = key_env(c.reader(k)).ok_or_else(|| {
                    usage(format!(
                        "{k} is reported, not read: run `tender credits set {k} --left N` after checking it"
                    ))
                })?;
                Ok((k.clone(), env))
            })
            .collect::<Result<_>>()?
    };
    if targets.is_empty() {
        if !quiet {
            say!("No credit service has an API reader.");
        }
        return Ok(0);
    }

    let has = |env: &str| std::env::var(env).is_ok_and(|v| !v.trim().is_empty());
    let missing: Vec<&str> = targets
        .iter()
        .map(|(_, e)| *e)
        .filter(|e| !has(e))
        .collect();
    if !missing.is_empty() && !broker::is_wrapped() {
        let mut keys: Vec<&str> = missing.clone();
        keys.sort_unstable();
        keys.dedup();
        let mut chosen: Vec<String> = targets.iter().map(|(k, _)| k.clone()).collect();
        if a.flag("--if-granted") {
            // Never ask: read only what a grant that is already live allows.
            let live: Vec<String> = broker::secrets()?
                .into_iter()
                .filter(|(_, g)| *g)
                .map(|(n, _)| n)
                .collect();
            chosen.retain(|k| {
                targets
                    .iter()
                    .find(|(t, _)| t == k)
                    .is_some_and(|(_, e)| has(e) || live.iter().any(|n| n == e))
            });
            keys.retain(|e| live.iter().any(|n| n == e));
            if chosen.is_empty() {
                return Ok(0);
            }
        }
        let mut args = vec!["credits".to_string(), "read".to_string()];
        args.extend(chosen);
        if quiet {
            args.push("--quiet".into());
        }
        if keys.is_empty() {
            // Everything chosen already has its key here.
        } else {
            return broker::exec_with_keys(
                &keys,
                &args,
                "tender: read credit balances (read-only, spends nothing)",
                !a.flag("--if-granted"),
            );
        }
    }

    let mut failed = 0;
    for (key, env) in &targets {
        if !has(env) {
            if !a.flag("--if-granted") {
                note!("{key}: {env} is not available");
                failed += 1;
            }
            continue;
        }
        let c = service(&ctx, key)?;
        let now = Utc::now();
        match read_live(c.reader(key), now) {
            Ok(reading) => {
                let (_, refill) =
                    CreditsState::update(&ctx.paths.credits_file(), |s| s.record(key, reading))?;
                if !quiet {
                    print_reading(&ctx, key, refill.is_some(), now);
                }
            }
            Err(e) => {
                note!("{key}: {e:#}");
                failed += 1;
            }
        }
    }
    Ok(i32::from(failed > 0))
}

fn set(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "credits set",
        values: &[
            &["--left"],
            &["--limit"],
            &["--dl-left"],
            &["--dl-limit"],
            &["--next-reset"],
            &["--plan"],
        ],
        repeatable: &[],
        flags: &[],
        max_positional: 1,
    }
    .parse(rest)?;
    let ctx = Ctx::from_env()?;
    let key = a
        .positional
        .first()
        .ok_or_else(|| usage("usage: tender credits set <service> --left N [--limit N] [--dl-left N] [--dl-limit N] [--next-reset <RFC 3339>] [--plan <name>]"))?;
    service(&ctx, key)?;
    let left: u64 = a
        .number("--left")?
        .ok_or_else(|| usage("`tender credits set` needs --left"))?;
    let next_reset = a
        .value("--next-reset")
        .map(|raw| {
            DateTime::parse_from_rfc3339(raw)
                .map(|t| t.with_timezone(&Utc))
                .map_err(|_| usage(format!("--next-reset is not RFC 3339: `{raw}`")))
        })
        .transpose()?;
    let now = Utc::now();
    let reading = Reading {
        at: now,
        source: Source::Reported,
        left,
        limit: a.number("--limit")?,
        dl_left: a.number("--dl-left")?,
        dl_limit: a.number("--dl-limit")?,
        next_reset,
        plan: a.value("--plan").map(str::to_string),
    };
    let (_, refill) = CreditsState::update(&ctx.paths.credits_file(), |s| s.record(key, reading))?;
    print_reading(&ctx, key, refill.is_some(), now);
    Ok(0)
}

fn spend(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "credits spend",
        values: &[&["--downloads"], &["--what"], &["--tag"]],
        repeatable: &[],
        flags: &[],
        max_positional: 2,
    }
    .parse(rest)?;
    let ctx = Ctx::from_env()?;
    let [key, amount] = a.positional.as_slice() else {
        return Err(usage(
            "usage: tender credits spend <service> <credits> [--downloads N] [--what <text>] [--tag <label>]",
        ));
    };
    service(&ctx, key)?;
    let credits: u64 = amount
        .parse()
        .map_err(|_| usage(format!("credits is not a whole number: `{amount}`")))?;
    let downloads: u64 = a.number("--downloads")?.unwrap_or(0);
    if credits == 0 && downloads == 0 {
        return Err(usage("nothing spent: give credits above 0 or --downloads"));
    }
    let now = Utc::now();
    append_spend(
        &ctx.paths.credits_ledger_file(),
        &Spend {
            ts: now,
            service: key.clone(),
            credits,
            downloads,
            what: a.value("--what").map(str::to_string),
            tag: a.value("--tag").map(str::to_string),
        },
    )?;
    print_reading(&ctx, key, false, now);
    Ok(0)
}

fn open(rest: &[String]) -> Result<i32> {
    let a = Spec {
        cmd: "credits open",
        values: &[],
        repeatable: &[],
        flags: &[],
        max_positional: 1,
    }
    .parse(rest)?;
    let ctx = Ctx::from_env()?;
    let key = a
        .positional
        .first()
        .ok_or_else(|| usage("usage: tender credits open <service>"))?;
    let url = service(&ctx, key)?
        .url
        .clone()
        .with_context(|| format!("[credits.{key}] has no url"))?;
    if !url.starts_with("https://") {
        bail!("[credits.{key}] url must start with https://");
    }
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    };
    Command::new(opener)
        .arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("opening {url}"))?;
    say!("opened {url}");
    Ok(0)
}

/// Lines for `tender status`.
pub fn status_lines(views: &[ServiceView], now: DateTime<Utc>) -> Vec<String> {
    let mut out = Vec::new();
    for v in views {
        out.push(v.summary(now));
        out.extend(notes(v).into_iter().map(|n| format!("  {n}")));
    }
    out
}
