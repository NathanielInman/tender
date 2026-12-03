//! `tender batch`: submit, status, collect, cancel, recover, discard.

use anyhow::{Context, Result, anyhow};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tender_core::Ctx;
use tender_core::batch::collect::{CollectSummary, Collected, already_collected, collect_batch};
use tender_core::batch::job::{
    BatchJobRecord, SUBMITTING, is_failed_like_state, is_succeeded_state, load_all_jobs, load_job,
    outstanding_jobs, short_batch_id, validate_short_id,
};
use tender_core::batch::manifest::{Defaults, parse_manifest, to_jsonl, validate};
use tender_core::batch::remote::{
    Recovery, SubmitOptions, cancel_batch, discard, poll_batch, recover, submit_batch,
    unresolved_submits,
};
use tender_core::error::{Kind, kind_of};
use tender_core::guard::check;
use tender_core::http::ApiClient;
use tender_core::store::{unique_suffix, write_atomic};

use crate::args::{Spec, usage};
use crate::broker::{has_key, is_wrapped, run_with_broker};
use crate::cmd_gen::ultra_note;
use crate::out::{note, say, say_json};

const PARTIAL: i32 = Kind::Partial as i32;
const UNKNOWN: i32 = Kind::Unknown as i32;

pub fn run(rest: &[String]) -> Result<i32> {
    let Some(sub) = rest.first() else {
        return Err(usage(
            "usage: tender batch <submit|status|collect|cancel|recover|discard> ...",
        ));
    };
    let tail = &rest[1..];
    match sub.as_str() {
        "submit" => submit(tail),
        "status" => status(tail),
        "collect" => collect(tail),
        "cancel" => cancel(tail),
        "recover" => cmd_recover(tail),
        "discard" => cmd_discard(tail),
        other => Err(usage(format!(
            "unknown batch subcommand `{other}` (expected submit|status|collect|cancel|recover|discard)"
        ))),
    }
}

fn check_id(raw: &str) -> Result<String> {
    let id = short_batch_id(raw);
    validate_short_id(&id).map_err(|e| usage(format!("{e}")))?;
    Ok(id)
}

const SNAPSHOT_PREFIX: &str = "manifest-";

fn is_snapshot(ctx: &Ctx, path: &Path) -> bool {
    path.parent() == Some(ctx.paths.runtime_dir.as_path())
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(SNAPSHOT_PREFIX))
}

/// Snapshots are removed by the run they were made for. Clear any whose approval never came.
fn clear_old_snapshots(ctx: &Ctx) {
    let Ok(entries) = std::fs::read_dir(&ctx.paths.runtime_dir) else {
        return;
    };
    for p in entries.flatten().map(|e| e.path()) {
        let old = std::fs::metadata(&p)
            .and_then(|m| m.modified())
            .is_ok_and(|t| {
                SystemTime::now()
                    .duration_since(t)
                    .is_ok_and(|d| d > Duration::from_secs(86_400))
            });
        if old && is_snapshot(ctx, &p) {
            let _ = std::fs::remove_file(p);
        }
    }
}

const SUBMIT: Spec = Spec {
    cmd: "batch submit",
    values: &[
        &["--model"],
        &["--aspect", "--aspect-ratio"],
        &["--size", "--image-size"],
        &["--tag"],
        &["--name", "--display-name"],
        &["--poll-secs"],
        &["--max-wait-mins"],
    ],
    repeatable: &[],
    flags: &[
        "--file-mode",
        "--wait",
        "--allow-paid",
        "--overwrite",
        "--dry-run",
        "--json",
    ],
    max_positional: 1,
};

fn submit(rest: &[String]) -> Result<i32> {
    let a = SUBMIT.parse(rest)?;
    let ctx = Ctx::from_env()?;
    let model = a.value("--model").unwrap_or(&ctx.cfg.default_model);
    let tag = a.value("--tag");
    let poll_secs: u64 = a.number("--poll-secs")?.unwrap_or(15).clamp(5, 60);
    let max_wait: u64 = a
        .number("--max-wait-mins")?
        .unwrap_or(24 * 60)
        .clamp(1, 72 * 60);
    let allow_paid = a.flag("--allow-paid");
    let dry_run = a.flag("--dry-run");
    let as_json = a.flag("--json");

    let manifest_arg = a
        .positional
        .first()
        .ok_or_else(|| usage("usage: tender batch submit <manifest.jsonl|-> [flags]"))?;
    let raw = if manifest_arg == "-" {
        std::io::read_to_string(std::io::stdin()).context("reading batch manifest from stdin")?
    } else {
        let raw = std::fs::read_to_string(manifest_arg)
            .with_context(|| format!("reading batch manifest {manifest_arg}"))?;
        if is_wrapped() && is_snapshot(&ctx, Path::new(manifest_arg)) {
            let _ = std::fs::remove_file(manifest_arg);
        }
        raw
    };
    let cwd = std::env::current_dir().context("determining current directory")?;
    let items = parse_manifest(
        &raw,
        &cwd,
        Defaults {
            aspect: a.value("--aspect").unwrap_or("1:1"),
            size: a.value("--size").unwrap_or("1K"),
            tag,
        },
    )?;
    let overwrite = a.flag("--overwrite");
    let (spec, buy) = validate(&items, model, overwrite, allow_paid || dry_run)?;
    check(&ctx, &buy)?;
    let est = buy.est_usd;

    if dry_run {
        let est_std = est / spec.batch_multiplier;
        let ultra_guard = ultra_note(&ctx, allow_paid);
        if as_json {
            say_json(&json!({
                "dry_run": true,
                "count": items.len(),
                "model": spec.id,
                "est_batch_usd": est,
                "est_standard_usd": est_std,
                "batch_multiplier": spec.batch_multiplier,
                "ultra_guard": ultra_guard,
            }))?;
        } else {
            say!(
                "dry-run: {} image(s) via {} | est batch ~${est:.3} (vs ~${est_std:.3} standard) [{ultra_guard}]",
                items.len(),
                spec.id,
            );
        }
        return Ok(0);
    }

    if !has_key() {
        // What gets approved is this copy, not whatever the file says by then.
        clear_old_snapshots(&ctx);
        let snap: PathBuf = ctx
            .paths
            .runtime_dir
            .join(format!("{SNAPSHOT_PREFIX}{}.jsonl", unique_suffix()));
        write_atomic(&snap, to_jsonl(&items)?.as_bytes())?;
        let mut args = vec![
            "batch".to_string(),
            "submit".to_string(),
            snap.display().to_string(),
            format!("--model={}", spec.id),
            format!("--poll-secs={poll_secs}"),
            format!("--max-wait-mins={max_wait}"),
        ];
        args.extend(tag.map(|t| format!("--tag={t}")));
        args.extend(a.value("--name").map(|n| format!("--name={n}")));
        for flag in [
            "--file-mode",
            "--wait",
            "--allow-paid",
            "--overwrite",
            "--json",
        ] {
            if a.flag(flag) {
                args.push(flag.to_string());
            }
        }
        let tag_note = tag.map(|t| format!(" [{t}]")).unwrap_or_default();
        let reason = format!(
            "Submit Nano Banana batch ({} images, {}, ~${est:.2}){tag_note}",
            items.len(),
            spec.id
        );
        let res = run_with_broker(&args, &reason);
        let _ = std::fs::remove_file(&snap);
        if let Some(code) = res? {
            return Ok(code);
        }
    }

    let client = ApiClient::from_env()?;
    let record = submit_batch(
        &ctx,
        &client,
        &items,
        spec.id,
        SubmitOptions {
            display_name: a.value("--name"),
            tag,
            force_file_mode: a.flag("--file-mode"),
            allow_paid,
            overwrite,
        },
    )?;

    if !a.flag("--wait") {
        if as_json {
            say_json(&record)?;
        } else {
            say!(
                "submitted {} ({} items, {}, ~${est:.2}) | next: `tender batch collect {}`",
                record.batch_name,
                record.items.len(),
                record.model,
                record.short_id
            );
        }
        return Ok(0);
    }

    note!(
        "submitted {} ({} items); polling every {poll_secs}s...",
        record.batch_name,
        record.items.len()
    );
    wait_and_collect(
        &ctx,
        &client,
        record,
        Duration::from_secs(poll_secs),
        Duration::from_secs(max_wait * 60),
        as_json,
    )
}

/// Consecutive failed checks before giving up on watching (not on the batch).
const MAX_CHECK_FAILURES: u32 = 20;

fn wait_and_collect(
    ctx: &Ctx,
    client: &ApiClient,
    record: BatchJobRecord,
    every: Duration,
    limit: Duration,
    as_json: bool,
) -> Result<i32> {
    let id = record.short_id.clone();
    let started = Instant::now();
    let mut last = record;
    let mut failures = 0u32;
    // The batch is bought whatever happens here, so nothing may read as "submit again".
    let stop = |last: &BatchJobRecord, why: &str| -> Result<i32> {
        if as_json {
            say_json(last)?;
        }
        note!(
            "error: {why}. The batch is submitted and still counts: do not resubmit. Run `tender batch collect {id}` later."
        );
        Ok(UNKNOWN)
    };
    loop {
        match collect_batch(ctx, client, &id) {
            Ok(Collected::Done(s)) => return report(&s, as_json),
            Ok(Collected::Failed(job)) => {
                if as_json {
                    say_json(&job)?;
                }
                note!("error: {}", failed_line(&job));
                return Ok(1);
            }
            Ok(Collected::Pending(job)) => {
                failures = 0;
                if job.state != last.state {
                    note!("batch {id}: {}", job.state);
                }
                last = *job;
            }
            Err(e) => {
                failures += 1;
                note!("batch {id}: check failed ({failures}): {e:#}");
                if failures >= MAX_CHECK_FAILURES {
                    return stop(&last, "gave up checking");
                }
            }
        }
        if started.elapsed() >= limit {
            return stop(&last, "still running after the time limit");
        }
        std::thread::sleep(every);
    }
}

fn failed_line(job: &BatchJobRecord) -> String {
    format!(
        "batch {} ended in {}: {}",
        job.short_id,
        job.state,
        job.last_error.as_deref().unwrap_or("no reason given")
    )
}

fn exit_for(s: &CollectSummary) -> i32 {
    if s.failed_count + s.unsaved_count > 0 {
        PARTIAL
    } else {
        0
    }
}

fn say_summary(s: &CollectSummary) {
    let verb = if s.already_collected {
        "already collected"
    } else {
        "collected"
    };
    let unsaved = if s.unsaved_count > 0 {
        format!(", {} not saved yet", s.unsaved_count)
    } else {
        String::new()
    };
    say!(
        "{verb} {}: {} ok, {} failed{unsaved} (${:.4}; wallet ${:.2} left)",
        s.short_id,
        s.succeeded_count,
        s.failed_count,
        s.total_cost_usd,
        s.wallet_remaining_usd
    );
}

fn warn_items(s: &CollectSummary) {
    for r in &s.results {
        match (&r.error, &r.saved_as) {
            (Some(e), Some(p)) => note!("  {}: {e} (paid image kept at {})", r.key, p.display()),
            (Some(e), None) => note!("  {}: {e}", r.key),
            (None, Some(p)) => note!(
                "  {}: {} was taken, saved as {}",
                r.key,
                r.out_path.display(),
                p.display()
            ),
            (None, None) => {}
        }
    }
    if s.unsaved_count > 0 {
        note!(
            "error: fix the paths above, then run `tender batch collect {}` again (it will not bill twice)",
            s.short_id
        );
    }
}

fn report(s: &CollectSummary, as_json: bool) -> Result<i32> {
    if as_json {
        say_json(s)?;
    } else {
        say_summary(s);
    }
    warn_items(s);
    Ok(exit_for(s))
}

fn say_job(job: &BatchJobRecord) {
    let collected = if job.collected_at.is_some() {
        "yes"
    } else {
        "no"
    };
    let note = match &job.last_error {
        Some(e) if job.collected_at.is_none() => format!(" | {e}"),
        _ => String::new(),
    };
    say!(
        "{} | {} | {} | items={} | collected={collected} | {}{note}",
        job.short_id,
        job.state,
        job.model,
        job.items.len(),
        job.tag.as_deref().unwrap_or("-"),
    );
}

const STATUS: Spec = Spec {
    cmd: "batch status",
    values: &[],
    repeatable: &[],
    flags: &["--local", "--json"],
    max_positional: 1,
};

fn status(rest: &[String]) -> Result<i32> {
    let a = STATUS.parse(rest)?;
    let ctx = Ctx::from_env()?;
    let as_json = a.flag("--json");
    let dir = ctx.paths.batches_dir();
    let id = a.positional.first().map(|s| check_id(s)).transpose()?;
    let (all, bad) = load_all_jobs(&dir);
    for p in &bad {
        note!("error: unreadable batch record {}", p.display());
    }

    if a.flag("--local") {
        if let Some(id) = id {
            let job =
                load_job(&dir, &id)?.ok_or_else(|| anyhow!("no local record of batch {id}"))?;
            if as_json {
                say_json(&job)?;
            } else {
                say_job(&job);
            }
        } else if as_json {
            say_json(&all)?;
        } else if all.is_empty() {
            say!("no local batches tracked ({})", dir.display());
        } else {
            all.iter().for_each(say_job);
        }
        return Ok(i32::from(!bad.is_empty()));
    }

    let targets: Vec<String> = match &id {
        Some(id) => vec![id.clone()],
        None => outstanding_jobs(&dir)
            .into_iter()
            .filter(|j| j.state != SUBMITTING)
            .map(|j| j.short_id)
            .collect(),
    };
    let mut jobs = Vec::new();
    let mut errors = Vec::new();
    if !targets.is_empty() {
        let mut args = vec!["batch".to_string(), "status".to_string()];
        args.extend(rest.iter().cloned());
        if let Some(code) = run_with_broker(&args, "Check Gemini batch job status")? {
            return Ok(code);
        }
        let client = ApiClient::from_env()?;
        for t in &targets {
            match poll_batch(&ctx, &client, t) {
                Ok(job) => jobs.push(job),
                Err(e) => errors.push(format!("{t}: {e:#}")),
            }
        }
    }
    let unresolved = if id.is_none() {
        unresolved_submits(&ctx)
    } else {
        Vec::new()
    };
    let shown: Vec<&BatchJobRecord> = if id.is_none() && targets.is_empty() {
        all.iter().collect()
    } else {
        jobs.iter().chain(unresolved.iter()).collect()
    };
    if as_json {
        match (&id, shown.as_slice()) {
            (Some(_), [one]) => say_json(one)?,
            _ => say_json(&shown)?,
        }
    } else if shown.is_empty() && errors.is_empty() {
        say!("no local batches tracked ({})", dir.display());
    } else {
        shown.into_iter().for_each(say_job);
    }
    for e in &errors {
        note!("error: {e}");
    }
    for j in &unresolved {
        note!(
            "error: {} may have been bought; run `tender batch recover {}`",
            j.short_id,
            j.short_id
        );
    }
    Ok(if !unresolved.is_empty() {
        UNKNOWN
    } else {
        i32::from(!errors.is_empty() || !bad.is_empty())
    })
}

const COLLECT: Spec = Spec {
    cmd: "batch collect",
    values: &[],
    repeatable: &[],
    flags: &["--all", "--json"],
    max_positional: 1,
};

fn collect(rest: &[String]) -> Result<i32> {
    let a = COLLECT.parse(rest)?;
    let ctx = Ctx::from_env()?;
    let as_json = a.flag("--json");
    let id = match (a.positional.first(), a.flag("--all")) {
        (Some(_), true) => return Err(usage("give a batch id or --all, not both")),
        // Bare `collect` means everything.
        (None, _) => None,
        (Some(id), false) => Some(check_id(id)?),
    };
    let dir = ctx.paths.batches_dir();
    let unresolved = unresolved_submits(&ctx);

    let targets: Vec<String> = match &id {
        Some(id) => {
            if let Some(done) = already_collected(&ctx, id)? {
                return report(&done, as_json);
            }
            vec![id.clone()]
        }
        None => outstanding_jobs(&dir)
            .into_iter()
            .filter(|j| j.state != SUBMITTING)
            .map(|j| j.short_id)
            .collect(),
    };
    if targets.is_empty() && unresolved.is_empty() {
        if as_json {
            say_json(&json!({"collected": [], "pending": [], "failed": [], "errors": []}))?;
        } else {
            say!("no uncollected batches");
        }
        return Ok(0);
    }
    let mut done = Vec::new();
    let mut pending = Vec::new();
    let mut failed = Vec::new();
    let mut errors = Vec::new();
    if !targets.is_empty() {
        let mut args = vec!["batch".to_string(), "collect".to_string()];
        args.extend(rest.iter().cloned());
        if let Some(code) = run_with_broker(&args, "Collect finished Nano Banana batch images")? {
            return Ok(code);
        }
        let client = ApiClient::from_env()?;
        for t in &targets {
            match collect_batch(&ctx, &client, t) {
                Ok(Collected::Done(s)) => {
                    if !as_json {
                        say_summary(&s);
                    }
                    warn_items(&s);
                    done.push(*s);
                }
                Ok(Collected::Pending(j)) => {
                    if !as_json {
                        say!("still pending {}: {}", j.short_id, j.state);
                    }
                    pending.push(*j);
                }
                Ok(Collected::Failed(j)) => {
                    note!("error: {}", failed_line(&j));
                    failed.push(*j);
                }
                Err(e) => {
                    note!("error: {t}: {e:#}");
                    errors.push((t.clone(), e));
                }
            }
        }
    }
    if as_json {
        match (&id, done.as_slice()) {
            (Some(_), [one]) => say_json(one)?,
            _ => say_json(&json!({
                "collected": done,
                "pending": pending,
                "failed": failed,
                "errors": errors
                    .iter()
                    .map(|(id, e)| json!({"id": id, "error": format!("{e:#}")}))
                    .collect::<Vec<_>>(),
            }))?,
        }
    }
    if id.is_none() {
        for j in &unresolved {
            note!(
                "error: {} may have been bought; run `tender batch recover {}`",
                j.short_id,
                j.short_id
            );
        }
        if !unresolved.is_empty() {
            return Ok(UNKNOWN);
        }
    }
    if done.iter().any(|s| exit_for(s) != 0) {
        return Ok(PARTIAL);
    }
    if let [(_, e)] = errors.as_slice()
        && let Some(k) = kind_of(e)
    {
        return Ok(k as i32);
    }
    let waiting_for_one = id.is_some() && !pending.is_empty();
    Ok(i32::from(
        !errors.is_empty() || !failed.is_empty() || waiting_for_one,
    ))
}

const CANCEL: Spec = Spec {
    cmd: "batch cancel",
    values: &[],
    repeatable: &[],
    flags: &["--json"],
    max_positional: 64,
};

fn cancel(rest: &[String]) -> Result<i32> {
    let a = CANCEL.parse(rest)?;
    let ctx = Ctx::from_env()?;
    if a.positional.is_empty() {
        return Err(usage("usage: tender batch cancel <id>..."));
    }
    let ids = a
        .positional
        .iter()
        .map(|s| check_id(s))
        .collect::<Result<Vec<_>>>()?;
    let mut args = vec!["batch".to_string(), "cancel".to_string()];
    args.extend(rest.iter().cloned());
    if let Some(code) = run_with_broker(&args, "Cancel Nano Banana batch job")? {
        return Ok(code);
    }
    let client = ApiClient::from_env()?;
    let mut jobs = Vec::new();
    let mut failures = 0;
    for id in &ids {
        match cancel_batch(&ctx, &client, id) {
            Ok(job) => {
                let what = if is_succeeded_state(&job.state) {
                    "finished before it could be cancelled; collect it"
                } else if is_failed_like_state(&job.state) {
                    "stopped"
                } else {
                    "cancel requested, not confirmed yet; check `tender batch status`"
                };
                failures += i32::from(!job.state.ends_with("_CANCELLED"));
                if !a.flag("--json") {
                    say!("{}: {what} ({})", job.batch_name, job.state);
                }
                jobs.push(job);
            }
            Err(e) => {
                failures += 1;
                note!("error: {id}: {e:#}");
            }
        }
    }
    if a.flag("--json") {
        say_json(&jobs)?;
    }
    Ok(i32::from(failures > 0))
}

const RECOVER: Spec = Spec {
    cmd: "batch recover",
    values: &[],
    repeatable: &[],
    flags: &[],
    max_positional: 1,
};

fn cmd_recover(rest: &[String]) -> Result<i32> {
    let a = RECOVER.parse(rest)?;
    let ctx = Ctx::from_env()?;
    let ids: Vec<String> = match a.positional.first() {
        Some(id) => vec![check_id(id)?],
        None => unresolved_submits(&ctx)
            .into_iter()
            .map(|j| j.short_id)
            .collect(),
    };
    if ids.is_empty() {
        say!("no unresolved submits");
        return Ok(0);
    }
    let mut args = vec!["batch".to_string(), "recover".to_string()];
    args.extend(rest.iter().cloned());
    if let Some(code) = run_with_broker(&args, "Look for interrupted Nano Banana batches")? {
        return Ok(code);
    }
    let client = ApiClient::from_env()?;
    let mut code = 0;
    for id in ids {
        match recover(&ctx, &client, &id) {
            Ok(Recovery::Found(job)) => say!(
                "{id} is {} ({}) | next: `tender batch collect {}`",
                job.batch_name,
                job.state,
                job.short_id
            ),
            Ok(Recovery::NotFound) => {
                code = code.max(1);
                say!(
                    "{id}: the API lists no such batch, so it was not created. Run `tender batch discard {id} --force`, then submit again."
                );
            }
            Err(e) => {
                code = UNKNOWN;
                note!("error: {id}: {e:#}");
            }
        }
    }
    Ok(code)
}

const DISCARD: Spec = Spec {
    cmd: "batch discard",
    values: &[],
    repeatable: &[],
    flags: &["--force"],
    max_positional: 1,
};

fn cmd_discard(rest: &[String]) -> Result<i32> {
    let a = DISCARD.parse(rest)?;
    let ctx = Ctx::from_env()?;
    let id = a
        .positional
        .first()
        .ok_or_else(|| usage("usage: tender batch discard <id> [--force]"))?;
    let job = discard(&ctx, &check_id(id)?, a.flag("--force"))?;
    say!("no longer tracking {}", job.short_id);
    Ok(0)
}
