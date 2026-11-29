//! `tender`: Nano Banana fuel tracker, paid Gemini API wrapper, and Waybar lamp module.

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Local, Utc};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};
use tender_core::antigravity::{AntigravityStatus, TranscriptScanner};
use tender_core::api::{
    GenRequest, generate, notify_board_refresh, preflight_check, scan_antigravity_now,
};
use tender_core::batch::{
    batch_preflight, cancel_batch, collect_batch, count_pending_batches, is_failed_like_state,
    is_succeeded_state, is_terminal_state, load_all_jobs, load_job, parse_manifest, poll_batch,
    submit_batch,
};
use tender_core::config::Config;
use tender_core::lamp::{Lamp, format_duration_hm, format_local_hhmm};
use tender_core::ledger::{
    LedgerEntry, State, WalletSummary, append_ledger_entry, count_active_markers, load_ledger,
    summarize_wallet,
};
use tender_core::models::resolve_model;
use tender_core::paths;

const USAGE: &str = "\
tender: Nano Banana quota monitor and Prepay API dispenser

Usage:
  tender bar                      Waybar custom module (prints JSON lines on changes)
  tender toggle [--center]        Open or close the tender-board drawer
  tender show [--center]          Open the tender-board drawer
  tender gen [-p|--prompt] <text> -o|--out <path> [--model <id>] [--ref <img_path>]...
             [--aspect 1:1] [--size 1K] [--tag <label>] [--allow-paid] [--dry-run] [--json]
                                  Generate one image via paid Gemini Prepay API (`broker`)
  tender batch submit <manifest.jsonl|-> [--model <id>] [--size 1K] [--aspect 1:1]
                      [--tag <label>] [--name <display>] [--file-mode] [--wait]
                      [--poll-secs 15] [--allow-paid] [--dry-run] [--json]
                                  Submit async batch image generation (50% off NB 2.1 / Lite)
  tender batch status [<id>] [--local] [--json]
                                  Check batch job status remotely (or locally with --local)
  tender batch collect [<id>|--all] [--json]
                                  Download finished batch images and log discounted costs
  tender batch cancel <id>        Cancel a running batch job
  tender status [--json]          Print Antigravity 5h bucket and Prepay wallet status
  tender lock                     Lock paid API calls (kill-switch)
  tender unlock                   Unlock paid API calls
  tender lock-toggle              Toggle paid API lock state
  tender deposit <usd> [--reset-spent]
                                  Set Prepay deposit limit (and optionally start new cycle)
  tender topup <usd>              Add USD to Prepay deposit limit and clear 402 block
  tender record-spend <usd> --model <id> [--tag <label>] [--tokens-in N]
             [--tokens-img N] [--tokens-txt N] [--tier standard|batch] [--mark-active]
                                  Append an external/manual API call to ledger.jsonl
  tender ledger [--limit N] [--all] [--json]
                                  Show recent API calls in the ledger
  tender open-billing             Open Google AI Studio billing in default browser
  tender doctor                   Verify config, brain logs, broker key, and tender-board
  tender --version
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    };
    std::process::exit(code);
}

fn run(args: &[String]) -> Result<i32> {
    let Some(cmd) = args.first() else {
        print!("{USAGE}");
        return Ok(0);
    };
    let rest = &args[1..];
    match cmd.as_str() {
        "bar" => cmd_bar(),
        cmd @ ("toggle" | "show") => cmd_toggle(cmd == "toggle", rest),
        "gen" => cmd_gen(rest),
        "batch" => cmd_batch(rest),
        "status" => cmd_status(rest),
        "lock" => cmd_set_lock(Some(true)),
        "unlock" => cmd_set_lock(Some(false)),
        "lock-toggle" => cmd_set_lock(None),
        "deposit" => cmd_deposit(rest),
        "topup" => cmd_topup(rest),
        "record-spend" => cmd_record_spend(rest),
        "ledger" => cmd_ledger(rest),
        "open-billing" => cmd_open_billing(),
        "doctor" => cmd_doctor(),
        "-V" | "--version" | "version" => {
            println!("tender {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            Ok(0)
        }
        other => bail!("unknown subcommand `{other}` (`tender --help` lists them)"),
    }
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn snapshot_all(
    scanner: &mut TranscriptScanner,
    cfg: &Config,
    now: DateTime<Utc>,
) -> Result<(AntigravityStatus, State, WalletSummary, usize)> {
    let brains = paths::discover_antigravity_brain_dirs(&cfg.antigravity_brain_dirs);
    let agy = scanner.scan(
        &brains,
        now,
        cfg.antigravity_window_hours,
        cfg.antigravity_estimated_cap,
    );
    let state = State::load(&paths::state_file(), cfg)?;
    let entries = load_ledger(&paths::ledger_file())?;
    let pending_batches = count_pending_batches(&paths::batches_dir());
    let active = count_active_markers(&paths::active_dir()) + pending_batches;
    let wallet = summarize_wallet(&state, &entries, cfg, now, active);
    Ok((agy, state, wallet, pending_batches))
}

fn cmd_bar() -> Result<i32> {
    let mut out = std::io::stdout().lock();
    let mut scanner = TranscriptScanner::default();
    let mut last_line = String::new();
    let mut last_scan = Instant::now() - Duration::from_secs(10);
    let mut last_eval = Instant::now() - Duration::from_secs(10);
    let mut last_state_mt: Option<SystemTime> = None;
    let mut last_ledger_mt: Option<SystemTime> = None;
    let mut last_cfg_mt: Option<SystemTime> = None;
    let mut last_active_mt: Option<SystemTime> = None;
    let mut last_batches_mt: Option<SystemTime> = None;
    let mut cached_agy: Option<AntigravityStatus> = None;

    loop {
        let state_p = paths::state_file();
        let ledger_p = paths::ledger_file();
        let cfg_p = paths::config_file();
        let active_p = paths::active_dir();
        let batches_p = paths::batches_dir();

        let st_mt = file_mtime(&state_p);
        let ld_mt = file_mtime(&ledger_p);
        let cf_mt = file_mtime(&cfg_p);
        let ac_mt = file_mtime(&active_p);
        let bt_mt = file_mtime(&batches_p);

        let files_changed = st_mt != last_state_mt
            || ld_mt != last_ledger_mt
            || cf_mt != last_cfg_mt
            || ac_mt != last_active_mt
            || bt_mt != last_batches_mt
            || last_line.is_empty();
        let scan_due = last_scan.elapsed() >= Duration::from_secs(2) || cached_agy.is_none();
        let eval_due = last_eval.elapsed() >= Duration::from_secs(5);

        if files_changed || scan_due || eval_due {
            last_state_mt = st_mt;
            last_ledger_mt = ld_mt;
            last_cfg_mt = cf_mt;
            last_active_mt = ac_mt;
            last_batches_mt = bt_mt;
            last_eval = Instant::now();

            let cfg = Config::load(&cfg_p).unwrap_or_default();
            let now = Utc::now();

            if scan_due {
                let brains = paths::discover_antigravity_brain_dirs(&cfg.antigravity_brain_dirs);
                cached_agy = Some(scanner.scan(
                    &brains,
                    now,
                    cfg.antigravity_window_hours,
                    cfg.antigravity_estimated_cap,
                ));
                last_scan = Instant::now();
            }

            if let Some(agy) = &cached_agy {
                let state = State::load(&state_p, &cfg).unwrap_or_default();
                let entries = load_ledger(&ledger_p).unwrap_or_default();
                let active = count_active_markers(&active_p) + count_pending_batches(&batches_p);
                let wallet = summarize_wallet(&state, &entries, &cfg, now, active);
                let line = Lamp::build(agy, &wallet, &cfg, now)
                    .with_pango_tooltip()
                    .to_json_line();

                if line != last_line {
                    writeln!(out, "{line}")?;
                    out.flush()?;
                    last_line = line;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(350));
    }
}

#[cfg(unix)]
fn cmd_toggle(is_toggle: bool, rest: &[String]) -> Result<i32> {
    use std::os::unix::net::UnixStream;

    let cfg = Config::load(&paths::config_file()).unwrap_or_default();
    let hint = tender_core::waybar::load_layout()
        .unwrap_or_default()
        .hint();
    let center = rest.iter().any(|a| a == "--center");
    let anchor = bar_anchor::anchor(&cfg.bar.namespace, hint, center);
    let cmd_name = if is_toggle { "toggle" } else { "show" };
    let msg = json!({ "cmd": cmd_name, "anchor": anchor });

    if let Ok(mut sock) = UnixStream::connect(paths::board_socket()) {
        writeln!(sock, "{msg}")?;
        sock.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut resp = String::new();
        let _ = BufReader::new(sock).read_line(&mut resp);
        return Ok(0);
    }

    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("tender-board")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("tender-board"));

    let mut command = Command::new(&exe);
    if let Some(a) = &anchor {
        command.arg("--anchor").arg(serde_json::to_string(a)?);
    }
    command
        .spawn()
        .with_context(|| format!("spawning `{}`", exe.display()))?;
    Ok(0)
}

#[cfg(not(unix))]
fn cmd_toggle(_is_toggle: bool, _rest: &[String]) -> Result<i32> {
    bail!("tender-board is only supported on Linux Wayland");
}

fn run_with_broker(args: &[String], reason: &str) -> Result<Option<i32>> {
    let has_key = std::env::var("NANO_BANANA_API_KEY").is_ok_and(|k| !k.trim().is_empty());
    if has_key {
        return Ok(None);
    }
    if std::env::var_os("TENDER_BROKER_WRAPPED").is_some() {
        bail!("NANO_BANANA_API_KEY is missing even inside broker exec");
    }
    let exe = std::env::current_exe().context("locating tender executable")?;
    let status = Command::new("broker")
        .args([
            "exec",
            "--request",
            "--reason",
            reason,
            "NANO_BANANA_API_KEY",
            "--",
        ])
        .arg(exe)
        .args(args)
        .env("TENDER_BROKER_WRAPPED", "1")
        .status()
        .context("running `broker exec` for NANO_BANANA_API_KEY")?;
    Ok(Some(status.code().unwrap_or(1)))
}

fn cmd_gen(rest: &[String]) -> Result<i32> {
    let cfg = Config::load(&paths::config_file())?;
    let mut prompt: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut model = cfg.default_model.clone();
    let mut refs = Vec::new();
    let mut aspect_ratio = "1:1".to_string();
    let mut image_size = "1K".to_string();
    let mut tag: Option<String> = None;
    let mut allow_paid = false;
    let mut dry_run = false;
    let mut as_json = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "-p" | "--prompt" => {
                i += 1;
                prompt = Some(
                    rest.get(i)
                        .ok_or_else(|| anyhow!("missing --prompt value"))?
                        .clone(),
                );
            }
            "-o" | "--out" => {
                i += 1;
                out_path = Some(PathBuf::from(
                    rest.get(i).ok_or_else(|| anyhow!("missing --out path"))?,
                ));
            }
            "--model" => {
                i += 1;
                model = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --model value"))?
                    .clone();
            }
            "--ref" => {
                i += 1;
                refs.push(PathBuf::from(
                    rest.get(i).ok_or_else(|| anyhow!("missing --ref path"))?,
                ));
            }
            "--aspect" | "--aspect-ratio" => {
                i += 1;
                aspect_ratio = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --aspect value"))?
                    .clone();
            }
            "--size" | "--image-size" => {
                i += 1;
                image_size = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --size value"))?
                    .clone();
            }
            "--tag" => {
                i += 1;
                tag = Some(
                    rest.get(i)
                        .ok_or_else(|| anyhow!("missing --tag value"))?
                        .clone(),
                );
            }
            "--allow-paid" => allow_paid = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            arg if !arg.starts_with('-') && prompt.is_none() => {
                prompt = Some(arg.to_string());
            }
            flag => bail!("unknown flag `{flag}` for `tender gen`"),
        }
        i += 1;
    }

    let prompt = prompt
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| anyhow!("--prompt (or positional prompt) is required"))?;
    let out_path = out_path.ok_or_else(|| anyhow!("--out is required"))?;

    let req = GenRequest {
        prompt,
        out_path,
        model,
        refs,
        aspect_ratio,
        image_size,
        tag,
        allow_paid: allow_paid || dry_run,
    };
    let (spec, _) = preflight_check(&req, &cfg)?;

    if dry_run {
        let agy = scan_antigravity_now(&cfg);
        let ultra_guard = if agy.on_cooldown || agy.remaining == 0 {
            "open (Antigravity on cooldown)".to_string()
        } else if allow_paid {
            "open (--allow-paid)".to_string()
        } else {
            format!(
                "gated (~{} Ultra left; use image-generator or pass --allow-paid)",
                agy.remaining
            )
        };
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "model": spec.id,
                    "aspect_ratio": req.aspect_ratio,
                    "image_size": req.image_size,
                    "out_path": req.out_path,
                    "est_cost_usd": spec.est_1k_std_usd,
                    "ultra_guard": ultra_guard,
                }))?
            );
        } else {
            println!(
                "dry-run: 1 image via {} ({} {}, ~${:.3} standard) -> {} [{}]",
                spec.id,
                req.image_size,
                req.aspect_ratio,
                spec.est_1k_std_usd,
                req.out_path.display(),
                ultra_guard
            );
        }
        return Ok(0);
    }

    let tag_note = req
        .tag
        .as_deref()
        .map(|t| format!(" [{t}]"))
        .unwrap_or_default();
    let reason = format!("Generate Nano Banana image ({}{tag_note})", spec.id);
    let mut wrapped_args = Vec::with_capacity(rest.len() + 1);
    wrapped_args.push("gen".to_string());
    wrapped_args.extend(rest.iter().cloned());
    if let Some(code) = run_with_broker(&wrapped_args, &reason)? {
        return Ok(code);
    }

    let res = generate(&req, &cfg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        println!(
            "generated {} ({}x{}, {} bytes) via {} (${:.4}; wallet ${:.2} / ${:.2} left)",
            res.out_path.display(),
            res.dimensions.0,
            res.dimensions.1,
            res.bytes,
            res.model,
            res.cost_usd,
            res.wallet_remaining_usd,
            cfg.default_deposit_usd
                .max(res.wallet_spent_usd + res.wallet_remaining_usd),
        );
    }
    Ok(0)
}

fn cmd_batch(rest: &[String]) -> Result<i32> {
    let Some(sub) = rest.first() else {
        bail!("usage: tender batch <submit|status|collect|cancel> ...");
    };
    let tail = &rest[1..];
    match sub.as_str() {
        "submit" => cmd_batch_submit(tail),
        "status" => cmd_batch_status(tail),
        "collect" => cmd_batch_collect(tail),
        "cancel" => cmd_batch_cancel(tail),
        other => {
            bail!("unknown batch subcommand `{other}` (expected submit|status|collect|cancel)")
        }
    }
}

fn cmd_batch_submit(rest: &[String]) -> Result<i32> {
    let cfg = Config::load(&paths::config_file())?;
    let mut manifest_arg: Option<String> = None;
    let mut model = cfg.default_model.clone();
    let mut aspect = "1:1".to_string();
    let mut size = "1K".to_string();
    let mut tag: Option<String> = None;
    let mut display_name: Option<String> = None;
    let mut force_file_mode = false;
    let mut wait = false;
    let mut poll_secs: u64 = 15;
    let mut allow_paid = false;
    let mut dry_run = false;
    let mut as_json = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--model" => {
                i += 1;
                model = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --model value"))?
                    .clone();
            }
            "--aspect" | "--aspect-ratio" => {
                i += 1;
                aspect = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --aspect value"))?
                    .clone();
            }
            "--size" | "--image-size" => {
                i += 1;
                size = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --size value"))?
                    .clone();
            }
            "--tag" => {
                i += 1;
                tag = Some(
                    rest.get(i)
                        .ok_or_else(|| anyhow!("missing --tag value"))?
                        .clone(),
                );
            }
            "--name" | "--display-name" => {
                i += 1;
                display_name = Some(
                    rest.get(i)
                        .ok_or_else(|| anyhow!("missing --name value"))?
                        .clone(),
                );
            }
            "--file-mode" => force_file_mode = true,
            "--wait" => wait = true,
            "--poll-secs" => {
                i += 1;
                let parsed: u64 = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --poll-secs value"))?
                    .parse()
                    .context("invalid --poll-secs value")?;
                poll_secs = parsed.clamp(5, 60);
            }
            "--allow-paid" => allow_paid = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            arg if (arg == "-" || !arg.starts_with('-')) && manifest_arg.is_none() => {
                manifest_arg = Some(arg.to_string());
            }
            flag => bail!("unknown flag `{flag}` for `tender batch submit`"),
        }
        i += 1;
    }

    let manifest_spec = manifest_arg
        .ok_or_else(|| anyhow!("usage: tender batch submit <manifest.jsonl|-> [flags]"))?;
    let cwd = std::env::current_dir().context("determining current directory")?;
    let raw_manifest = if manifest_spec == "-" {
        use std::io::Read;
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .context("reading batch manifest from stdin")?;
        s
    } else {
        std::fs::read_to_string(&manifest_spec)
            .with_context(|| format!("reading batch manifest {manifest_spec}"))?
    };

    let items = parse_manifest(&raw_manifest, &cwd, &aspect, &size, tag.as_deref())?;
    let (spec, _, est_batch_usd) = batch_preflight(&items, &model, allow_paid || dry_run, &cfg)?;
    let est_std_usd = if spec.batch_multiplier > 0.0 {
        est_batch_usd / spec.batch_multiplier
    } else {
        est_batch_usd
    };

    if dry_run {
        let mode = if force_file_mode {
            "file"
        } else {
            "inline-or-file"
        };
        let agy = scan_antigravity_now(&cfg);
        let ultra_guard = if agy.on_cooldown || agy.remaining == 0 {
            "open (Antigravity on cooldown)".to_string()
        } else if allow_paid {
            "open (--allow-paid)".to_string()
        } else {
            format!(
                "gated (~{} Ultra left; use image-generator or pass --allow-paid)",
                agy.remaining
            )
        };
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "count": items.len(),
                    "model": spec.id,
                    "mode": mode,
                    "est_batch_usd": est_batch_usd,
                    "est_standard_usd": est_std_usd,
                    "batch_multiplier": spec.batch_multiplier,
                    "ultra_guard": ultra_guard,
                }))?
            );
        } else {
            println!(
                "dry-run: {} image(s) via {} ({}) | est batch ~${:.3} (vs ~${:.3} standard) [{}]",
                items.len(),
                spec.id,
                mode,
                est_batch_usd,
                est_std_usd,
                ultra_guard
            );
        }
        return Ok(0);
    }

    let has_key = std::env::var("NANO_BANANA_API_KEY").is_ok_and(|k| !k.trim().is_empty());
    if !has_key {
        let mut temp_file: Option<PathBuf> = None;
        let mut forwarded = Vec::with_capacity(rest.len() + 2);
        forwarded.push("batch".to_string());
        forwarded.push("submit".to_string());

        let mut replaced_stdin = false;
        for arg in rest {
            if manifest_spec == "-" && arg == "-" && !replaced_stdin {
                std::fs::create_dir_all(paths::runtime_dir())?;
                let tmp =
                    paths::runtime_dir().join(format!("batch-stdin-{}.jsonl", std::process::id()));
                let resolved_jsonl = items
                    .iter()
                    .map(|it| {
                        json!({
                            "key": it.key,
                            "prompt": it.prompt,
                            "out": it.out_path,
                            "aspect": it.aspect_ratio,
                            "size": it.image_size,
                            "refs": it.refs,
                            "tag": it.tag,
                        })
                        .to_string()
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                std::fs::write(&tmp, format!("{resolved_jsonl}\n"))?;
                forwarded.push(tmp.display().to_string());
                temp_file = Some(tmp);
                replaced_stdin = true;
            } else {
                forwarded.push(arg.clone());
            }
        }

        let tag_note = tag
            .as_deref()
            .map(|t| format!(" [{t}]"))
            .unwrap_or_default();
        let reason = format!(
            "Submit Nano Banana batch ({} images, {}{tag_note})",
            items.len(),
            spec.id
        );
        let res = run_with_broker(&forwarded, &reason);
        if let Some(tmp) = temp_file {
            let _ = std::fs::remove_file(tmp);
        }
        if let Some(code) = res? {
            return Ok(code);
        }
    }

    let record = submit_batch(
        &items,
        spec.id,
        display_name.as_deref(),
        tag.as_deref(),
        force_file_mode,
        allow_paid,
        &cfg,
    )?;

    if !wait {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&record)?);
        } else {
            println!(
                "submitted {} ({} items, {}, mode={}) | next: `tender batch collect {}`",
                record.batch_name,
                record.items.len(),
                record.model,
                record.input_mode,
                record.short_id
            );
        }
        return Ok(0);
    }

    eprintln!(
        "submitted {} ({} items); polling every {poll_secs}s...",
        record.batch_name,
        record.items.len()
    );
    let mut current = record;
    while !is_terminal_state(&current.state) {
        std::thread::sleep(Duration::from_secs(poll_secs));
        let (updated, _) = poll_batch(&current.short_id, &cfg)?;
        current = updated;
        eprintln!("batch {}: {}", current.short_id, current.state);
    }

    if !is_succeeded_state(&current.state) {
        let err = current
            .last_error
            .as_deref()
            .unwrap_or("batch did not succeed");
        bail!(
            "batch {} ended in {}: {err}",
            current.short_id,
            current.state
        );
    }

    let summary = collect_batch(&current.short_id, &cfg)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        println!(
            "collected {}: {} ok, {} failed (${:.4} spent; wallet ${:.2} left)",
            summary.batch_name,
            summary.succeeded_count,
            summary.failed_count,
            summary.total_cost_usd,
            summary.wallet_remaining_usd
        );
    }
    Ok(0)
}

fn cmd_batch_status(rest: &[String]) -> Result<i32> {
    let cfg = Config::load(&paths::config_file())?;
    let mut id: Option<String> = None;
    let mut local_only = false;
    let mut as_json = false;
    for arg in rest {
        match arg.as_str() {
            "--local" => local_only = true,
            "--json" => as_json = true,
            s if !s.starts_with('-') && id.is_none() => id = Some(s.to_string()),
            other => bail!("unknown argument `{other}` for `tender batch status`"),
        }
    }

    if local_only {
        if let Some(id) = id {
            let job = load_job(&paths::batches_dir(), &id)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&job)?);
            } else {
                println!(
                    "{} | {} | {} | items={} | collected={}",
                    job.short_id,
                    job.state,
                    job.model,
                    job.items.len(),
                    job.collected_at.is_some()
                );
            }
        } else {
            let jobs = load_all_jobs(&paths::batches_dir());
            if as_json {
                println!("{}", serde_json::to_string_pretty(&jobs)?);
            } else if jobs.is_empty() {
                println!(
                    "no local batches tracked ({})",
                    paths::batches_dir().display()
                );
            } else {
                for job in jobs {
                    let tag = job.tag.as_deref().unwrap_or("-");
                    println!(
                        "{} | {} | {} | items={} | collected={} | {tag}",
                        job.short_id,
                        job.state,
                        job.model,
                        job.items.len(),
                        job.collected_at.is_some()
                    );
                }
            }
        }
        return Ok(0);
    }

    let local_jobs = load_all_jobs(&paths::batches_dir());
    let pending_ids: Vec<String> = if let Some(target) = &id {
        vec![target.clone()]
    } else {
        local_jobs
            .iter()
            .filter(|j| j.collected_at.is_none() && !is_failed_like_state(&j.state))
            .map(|j| j.short_id.clone())
            .collect()
    };

    if pending_ids.is_empty() {
        if as_json {
            println!("{}", serde_json::to_string_pretty(&local_jobs)?);
        } else if local_jobs.is_empty() {
            println!(
                "no local batches tracked ({})",
                paths::batches_dir().display()
            );
        } else {
            for job in local_jobs {
                println!(
                    "{} | {} | {} | items={} | collected={}",
                    job.short_id,
                    job.state,
                    job.model,
                    job.items.len(),
                    job.collected_at.is_some()
                );
            }
        }
        return Ok(0);
    }

    let mut wrapped = vec!["batch".to_string(), "status".to_string()];
    wrapped.extend(rest.iter().cloned());
    if let Some(code) = run_with_broker(&wrapped, "Check Gemini batch job status")? {
        return Ok(code);
    }

    let mut polled = Vec::new();
    for bid in pending_ids {
        let (rec, _) = poll_batch(&bid, &cfg)?;
        polled.push(rec);
    }

    if as_json {
        if id.is_some() && polled.len() == 1 {
            println!("{}", serde_json::to_string_pretty(&polled[0])?);
        } else {
            println!("{}", serde_json::to_string_pretty(&polled)?);
        }
    } else {
        for rec in polled {
            println!(
                "{} | {} | {} | items={} | collected={}",
                rec.short_id,
                rec.state,
                rec.model,
                rec.items.len(),
                rec.collected_at.is_some()
            );
        }
    }
    Ok(0)
}

fn cmd_batch_collect(rest: &[String]) -> Result<i32> {
    let cfg = Config::load(&paths::config_file())?;
    let mut id: Option<String> = None;
    let mut all = false;
    let mut as_json = false;
    for arg in rest {
        match arg.as_str() {
            "--all" => all = true,
            "--json" => as_json = true,
            s if !s.starts_with('-') && id.is_none() => id = Some(s.to_string()),
            other => bail!("unknown argument `{other}` for `tender batch collect`"),
        }
    }
    if id.is_none() && !all {
        bail!("usage: tender batch collect <id> | --all [--json]");
    }

    let mut wrapped = vec!["batch".to_string(), "collect".to_string()];
    wrapped.extend(rest.iter().cloned());
    if let Some(code) = run_with_broker(&wrapped, "Collect finished Nano Banana batch images")? {
        return Ok(code);
    }

    if let Some(bid) = id {
        let summary = collect_batch(&bid, &cfg)?;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&summary)?);
        } else if summary.already_collected {
            println!(
                "batch {} already collected ({} ok, {} failed, ${:.4})",
                summary.short_id,
                summary.succeeded_count,
                summary.failed_count,
                summary.total_cost_usd
            );
        } else {
            println!(
                "collected {}: {} ok, {} failed (${:.4} spent; wallet ${:.2} left)",
                summary.batch_name,
                summary.succeeded_count,
                summary.failed_count,
                summary.total_cost_usd,
                summary.wallet_remaining_usd
            );
        }
        return Ok(0);
    }

    let uncollected: Vec<_> = load_all_jobs(&paths::batches_dir())
        .into_iter()
        .filter(|j| j.collected_at.is_none() && !is_failed_like_state(&j.state))
        .collect();
    if uncollected.is_empty() {
        if as_json {
            println!("[]");
        } else {
            println!("no uncollected batches");
        }
        return Ok(0);
    }

    let mut summaries = Vec::new();
    for job in uncollected {
        let (polled, _) = poll_batch(&job.short_id, &cfg)?;
        if is_succeeded_state(&polled.state) {
            let s = collect_batch(&polled.short_id, &cfg)?;
            if !as_json {
                println!(
                    "collected {}: {} ok, {} failed (${:.4})",
                    s.short_id, s.succeeded_count, s.failed_count, s.total_cost_usd
                );
            }
            summaries.push(s);
        } else if !as_json {
            println!("still pending {}: {}", polled.short_id, polled.state);
        }
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&summaries)?);
    }
    Ok(0)
}

fn cmd_batch_cancel(rest: &[String]) -> Result<i32> {
    let cfg = Config::load(&paths::config_file())?;
    let id = rest
        .first()
        .filter(|s| !s.starts_with('-'))
        .ok_or_else(|| anyhow!("usage: tender batch cancel <id>"))?;
    let mut wrapped = vec!["batch".to_string(), "cancel".to_string()];
    wrapped.extend(rest.iter().cloned());
    if let Some(code) = run_with_broker(&wrapped, "Cancel Nano Banana batch job")? {
        return Ok(code);
    }
    let rec = cancel_batch(id, &cfg)?;
    println!("cancelled {} ({})", rec.batch_name, rec.state);
    Ok(0)
}

fn cmd_status(rest: &[String]) -> Result<i32> {
    let as_json = rest.iter().any(|a| a == "--json");
    let cfg = Config::load(&paths::config_file())?;
    let now = Utc::now();
    let mut scanner = TranscriptScanner::default();
    let (agy, state, wallet, pending_batches) = snapshot_all(&mut scanner, &cfg, now)?;
    let lamp = Lamp::build(&agy, &wallet, &cfg, now);

    if as_json {
        let payload = json!({
            "lamp": lamp,
            "pending_batches": pending_batches,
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
                "remaining_usd": wallet.remaining_usd,
                "saturation_pct": wallet.saturation_pct,
                "calls_in_cycle": wallet.calls_in_cycle,
                "today_spent_usd": wallet.today_spent_usd,
                "today_calls": wallet.today_calls,
                "in_flight_count": wallet.in_flight_count,
                "api_active": wallet.api_active,
                "api_locked": wallet.api_locked,
                "exhausted_402": wallet.exhausted_402,
                "cycle_since": state.cycle_since,
                "last_api_call_at": state.last_api_call_at,
            }
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(0);
    }

    println!("Lamp: {} [{}]", lamp.text, lamp.class);
    match (agy.on_cooldown, agy.reset_at) {
        (true, Some(r)) => println!(
            "Antigravity 5h: 0 / ~{} left (ON RESET until {} / {} remaining; {} used, {} files)",
            agy.estimated_cap,
            format_local_hhmm(r),
            format_duration_hm((r - now).num_seconds()),
            agy.used,
            agy.scanned_files
        ),
        (false, Some(r)) => println!(
            "Antigravity 5h: ~{} / ~{} left ({} used; rolls at {} / {}; {} files)",
            agy.remaining,
            agy.estimated_cap,
            agy.used,
            format_local_hhmm(r),
            format_duration_hm((r - now).num_seconds()),
            agy.scanned_files
        ),
        _ => println!(
            "Antigravity 5h: ~{} / ~{} left (idle; {} files)",
            agy.remaining, agy.estimated_cap, agy.scanned_files
        ),
    }
    println!(
        "Gemini API Prepay: ${:.4} spent / ${:.2} deposit ({:.1}% saturated, ${:.2} left, {} calls)",
        wallet.spent_usd,
        wallet.deposit_usd,
        wallet.saturation_pct,
        wallet.remaining_usd,
        wallet.calls_in_cycle
    );
    let batch_note = if pending_batches > 0 {
        format!(" | pending_batches: {pending_batches}")
    } else {
        String::new()
    };
    println!(
        "API control: {} | today: ${:.4} ({} calls) | active_in_flight: {}{batch_note}",
        if wallet.api_locked {
            "LOCKED"
        } else {
            "unlocked"
        },
        wallet.today_spent_usd,
        wallet.today_calls,
        wallet.in_flight_count
    );
    if let Some(err) = &state.last_error {
        println!("Last error: {err}");
    }
    Ok(0)
}

fn cmd_set_lock(target: Option<bool>) -> Result<i32> {
    let cfg = Config::load(&paths::config_file())?;
    let mut state = State::load(&paths::state_file(), &cfg)?;
    state.api_locked = target.unwrap_or(!state.api_locked);
    state.save_atomic(&paths::state_file())?;
    notify_board_refresh();
    println!(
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
        .with_context(|| format!("invalid USD `{raw}`"))?;
    if !val.is_finite() || val < 0.0 {
        bail!("USD amount must be a non-negative finite number");
    }
    Ok(val)
}

fn cmd_deposit(rest: &[String]) -> Result<i32> {
    let mut amount: Option<f64> = None;
    let mut reset_spent = false;
    for arg in rest {
        if arg == "--reset-spent" {
            reset_spent = true;
        } else if arg.starts_with('-') {
            bail!("unknown flag `{arg}` for `tender deposit`");
        } else {
            amount = Some(parse_usd(arg)?);
        }
    }
    let usd = amount.ok_or_else(|| anyhow!("usage: tender deposit <usd> [--reset-spent]"))?;
    let cfg = Config::load(&paths::config_file())?;
    let mut state = State::load(&paths::state_file(), &cfg)?;
    state.deposit_usd = usd;
    state.exhausted_402_at = None;
    if reset_spent {
        state.cycle_since = Some(Utc::now());
        state.last_error = None;
    }
    state.save_atomic(&paths::state_file())?;
    notify_board_refresh();
    println!(
        "deposit set to ${:.2}{}",
        state.deposit_usd,
        if reset_spent {
            " (new cycle started)"
        } else {
            ""
        }
    );
    Ok(0)
}

fn cmd_topup(rest: &[String]) -> Result<i32> {
    let raw = rest
        .first()
        .ok_or_else(|| anyhow!("usage: tender topup <usd>"))?;
    let add = parse_usd(raw)?;
    if add <= 0.0 {
        bail!("topup amount must be greater than zero");
    }
    let cfg = Config::load(&paths::config_file())?;
    let mut state = State::load(&paths::state_file(), &cfg)?;
    state.deposit_usd += add;
    state.exhausted_402_at = None;
    state.last_error = None;
    state.save_atomic(&paths::state_file())?;
    notify_board_refresh();
    println!(
        "topped up +${add:.2} -> deposit limit now ${:.2}",
        state.deposit_usd
    );
    Ok(0)
}

fn cmd_record_spend(rest: &[String]) -> Result<i32> {
    let cfg = Config::load(&paths::config_file())?;
    let mut cost: Option<f64> = None;
    let mut model = cfg.default_model.clone();
    let mut tag: Option<String> = None;
    let mut tokens_in = 0u64;
    let mut tokens_img = 0u64;
    let mut tokens_txt = 0u64;
    let mut tier = "standard".to_string();
    let mut aspect = "1:1".to_string();
    let mut size = "1K".to_string();
    let mut mark_active = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--model" => {
                i += 1;
                model = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --model"))?
                    .clone();
            }
            "--tag" => {
                i += 1;
                tag = Some(rest.get(i).ok_or_else(|| anyhow!("missing --tag"))?.clone());
            }
            "--tokens-in" => {
                i += 1;
                tokens_in = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --tokens-in"))?
                    .parse()?;
            }
            "--tokens-img" => {
                i += 1;
                tokens_img = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --tokens-img"))?
                    .parse()?;
            }
            "--tokens-txt" => {
                i += 1;
                tokens_txt = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --tokens-txt"))?
                    .parse()?;
            }
            "--tier" => {
                i += 1;
                tier = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --tier"))?
                    .clone();
            }
            "--aspect" => {
                i += 1;
                aspect = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --aspect"))?
                    .clone();
            }
            "--size" => {
                i += 1;
                size = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --size"))?
                    .clone();
            }
            "--mark-active" => mark_active = true,
            arg if !arg.starts_with('-') && cost.is_none() => cost = Some(parse_usd(arg)?),
            other => bail!("unexpected argument `{other}` for `tender record-spend`"),
        }
        i += 1;
    }

    let cost_usd = cost.ok_or_else(|| anyhow!("usage: tender record-spend <usd> --model <id>"))?;
    let spec = resolve_model(&model)?;
    let now = Utc::now();

    let mut state = State::load(&paths::state_file(), &cfg)?;
    if !paths::state_file().exists() {
        state.save_atomic(&paths::state_file())?;
    }
    append_ledger_entry(
        &paths::ledger_file(),
        &LedgerEntry {
            ts: now,
            model: spec.id.to_string(),
            service_tier: tier,
            aspect_ratio: aspect,
            image_size: size,
            input_tokens: tokens_in,
            image_output_tokens: tokens_img,
            text_thought_tokens: tokens_txt,
            cost_usd,
            tag,
            out_path: None,
            http_status: 200,
            error: None,
        },
    )?;

    if mark_active {
        state.last_api_call_at = Some(now);
        state.save_atomic(&paths::state_file())?;
    }
    notify_board_refresh();
    println!(
        "recorded ${cost_usd:.4} ({}) in {}",
        spec.id,
        paths::ledger_file().display()
    );
    Ok(0)
}

fn cmd_ledger(rest: &[String]) -> Result<i32> {
    let mut limit = 15usize;
    let mut show_all = false;
    let mut as_json = false;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--limit" => {
                i += 1;
                limit = rest
                    .get(i)
                    .ok_or_else(|| anyhow!("missing --limit"))?
                    .parse()?;
            }
            "--all" => show_all = true,
            "--json" => as_json = true,
            other => bail!("unknown flag `{other}` for `tender ledger`"),
        }
        i += 1;
    }

    let cfg = Config::load(&paths::config_file())?;
    let state = State::load(&paths::state_file(), &cfg)?;
    let entries = load_ledger(&paths::ledger_file())?;
    let mut filtered: Vec<LedgerEntry> = entries
        .into_iter()
        .filter(|e| show_all || state.cycle_since.is_none_or(|s| e.ts >= s))
        .collect();
    filtered.reverse();
    filtered.truncate(limit);

    if as_json {
        println!("{}", serde_json::to_string_pretty(&filtered)?);
        return Ok(0);
    }

    if filtered.is_empty() {
        println!("no ledger entries yet ({})", paths::ledger_file().display());
        return Ok(0);
    }

    for e in &filtered {
        let local = e.ts.with_timezone(&Local).format("%Y-%m-%d %H:%M");
        let tag = e.tag.as_deref().unwrap_or("-");
        println!(
            "{local} | {} | {} | {} | ${:.4} | http={} | {tag}",
            e.model, e.image_size, e.service_tier, e.cost_usd, e.http_status
        );
    }
    Ok(0)
}

fn cmd_open_billing() -> Result<i32> {
    let cfg = Config::load(&paths::config_file())?;
    #[cfg(target_os = "linux")]
    let res = Command::new("xdg-open")
        .arg(&cfg.billing_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    #[cfg(target_os = "macos")]
    let res = Command::new("open")
        .arg(&cfg.billing_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    #[cfg(target_os = "windows")]
    let res = Command::new("cmd")
        .args(["/C", "start", "", &cfg.billing_url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    res.with_context(|| format!("opening {}", cfg.billing_url))?;
    println!("opened {}", cfg.billing_url);
    Ok(0)
}

fn cmd_doctor() -> Result<i32> {
    let cfg = Config::load(&paths::config_file())?;
    let mut failures = 0u32;

    println!(
        "config: {} ({})",
        paths::config_file().display(),
        if paths::config_file().exists() {
            "present"
        } else {
            "using defaults"
        }
    );
    println!(
        "state:  {} ({})",
        paths::state_file().display(),
        if paths::state_file().exists() {
            "present"
        } else {
            "uninitialized"
        }
    );
    println!(
        "ledger: {} ({})",
        paths::ledger_file().display(),
        if paths::ledger_file().exists() {
            "present"
        } else {
            "empty"
        }
    );

    let brains = paths::discover_antigravity_brain_dirs(&cfg.antigravity_brain_dirs);
    if brains.is_empty() {
        println!(
            "brains: NONE FOUND (checked ~/.t3/userdata/providers/antigravity/*/antigravity-acp/brain and ~/.gemini/antigravity/brain)"
        );
        failures += 1;
    } else {
        let mut scanner = TranscriptScanner::default();
        let st = scanner.scan(
            &brains,
            Utc::now(),
            cfg.antigravity_window_hours,
            cfg.antigravity_estimated_cap,
        );
        println!(
            "brains: {} dir(s), {} recent transcript(s), used={}/~{}",
            brains.len(),
            st.scanned_files,
            st.used,
            st.estimated_cap
        );
    }

    let broker_out = Command::new("broker").args(["ls", "--json"]).output();
    match broker_out {
        Ok(out) if out.status.success() => {
            let txt = String::from_utf8_lossy(&out.stdout);
            let has_key = serde_json::from_str::<Vec<serde_json::Value>>(&txt)
                .map(|arr| {
                    arr.iter().any(|v| {
                        v.get("name").and_then(|n| n.as_str()) == Some("NANO_BANANA_API_KEY")
                    })
                })
                .unwrap_or(false);
            if has_key {
                println!("broker: NANO_BANANA_API_KEY present");
            } else {
                println!("broker: MISSING NANO_BANANA_API_KEY");
                failures += 1;
            }
        }
        Ok(out) => {
            println!("broker: `broker ls --json` exited with {}", out.status);
            failures += 1;
        }
        Err(e) => {
            println!("broker: not available ({e})");
            failures += 1;
        }
    }

    let board = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("tender-board")))
        .filter(|p| p.is_file());
    if let Some(p) = board {
        println!("board:  {}", p.display());
    } else {
        println!("board:  tender-board not found next to tender executable");
        failures += 1;
    }

    if failures > 0 {
        bail!("doctor found {failures} issue(s)");
    }
    Ok(0)
}
