//! `tender`: fuel gauge for paid generation (Nano Banana quota and Prepay, plus monthly credit
//! services such as ElevenLabs, Suno and Meshy), paid Gemini API wrapper, and Waybar lamp.

mod args;
mod broker;
mod cmd_bar;
mod cmd_batch;
mod cmd_credits;
mod cmd_gen;
mod cmd_wallet;
mod out;

use anyhow::Result;
use args::usage;
use out::{note, say};
use tender_core::error::exit_code;

const USAGE: &str = "\
tender: generation fuel gauge (Nano Banana quota, Prepay, monthly credits) and Prepay API dispenser

Usage:
  tender bar                      Waybar custom module (prints JSON lines on changes)
  tender toggle [--center]        Open or close the tender-board drawer
  tender show [--center]          Open the tender-board drawer
  tender gen [-p|--prompt] <text> -o|--out <path> [--model <id>] [--ref <img_path>]...
             [--aspect 1:1] [--size 1K] [--tag <label>] [--allow-paid] [--overwrite]
             [--dry-run] [--json]
                                  Generate one image via paid Gemini Prepay API (`broker`)
  tender batch submit <manifest.jsonl|-> [--model <id>] [--size 1K] [--aspect 1:1]
                      [--tag <label>] [--name <display>] [--file-mode] [--wait]
                      [--poll-secs 15] [--max-wait-mins 1440] [--allow-paid]
                      [--overwrite] [--dry-run] [--json]
                                  Submit async batch image generation (50% off NB 2.1 / Lite)
  tender batch status [<id>] [--local] [--json]
                                  Check batch jobs remotely (or locally with --local)
  tender batch collect [<id>|--all] [--json]
                                  Save finished batch images and log their cost (default: all)
  tender batch cancel <id>... [--json]
                                  Ask the API to stop batches and report what happened
  tender batch recover [<id>]     Find batches whose submit was interrupted
  tender batch discard <id> [--force]
                                  Stop tracking a batch
  tender status [--json]          Print Antigravity 5h bucket and Prepay wallet status
  tender credits [--json]         Show monthly credit services ([credits.*] in config.toml)
  tender credits read [<service>...] [--if-granted] [--quiet]
                                  Read balances from the APIs through broker (asks for a grant;
                                  --if-granted only uses one that is already live)
  tender credits set <service> --left N [--limit N] [--dl-left N] [--dl-limit N]
                     [--next-reset <RFC 3339>] [--plan <name>]
                                  Record a balance someone checked (Suno: after account-usage)
  tender credits spend <service> <credits> [--downloads N] [--what <text>] [--tag <label>]
                                  Record credits spent, so the balance drops before the next read
  tender credits open <service>   Open the service's usage page (`url` in its config)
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
  tender ledger --repair          Drop unreadable ledger lines (keeps the original)
  tender open-billing             Open Google AI Studio billing in default browser
  tender doctor                   Verify config, state, ledger, batches, broker and board
  tender --version

Exit codes:
  0 done   1 failed, nothing bought   2 bad arguments
  3 bought, but an image was refused or not saved
  4 outcome unknown, may have been bought: do not retry blindly
  5 refused by tender (locked, capped, 402, included quota first)   6 rate limited
";

fn main() {
    let args: Result<Vec<String>> = std::env::args_os()
        .skip(1)
        .map(|a| {
            a.into_string()
                .map_err(|a| usage(format!("argument is not UTF-8: {}", a.to_string_lossy())))
        })
        .collect();
    let code = match args.and_then(|a| run(&a)) {
        Ok(code) => code,
        Err(e) => {
            note!("error: {e:#}");
            exit_code(&e)
        }
    };
    std::process::exit(code);
}

fn run(args: &[String]) -> Result<i32> {
    let wants_help = args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "-h" || a == "--help");
    let Some(cmd) = args.first().filter(|c| !wants_help && *c != "help") else {
        say!("{}", USAGE.trim_end());
        return Ok(0);
    };
    let rest = &args[1..];
    match cmd.as_str() {
        "bar" => cmd_bar::bar(rest),
        "toggle" => cmd_bar::toggle("toggle", rest),
        "show" => cmd_bar::toggle("show", rest),
        "gen" => cmd_gen::run(rest),
        "batch" => cmd_batch::run(rest),
        "status" => cmd_wallet::status(rest),
        "credits" => cmd_credits::run(rest),
        "lock" => cmd_wallet::set_lock("lock", Some(true), rest),
        "unlock" => cmd_wallet::set_lock("unlock", Some(false), rest),
        "lock-toggle" => cmd_wallet::set_lock("lock-toggle", None, rest),
        "deposit" => cmd_wallet::deposit(rest),
        "topup" => cmd_wallet::topup(rest),
        "record-spend" => cmd_wallet::record_spend(rest),
        "ledger" => cmd_wallet::ledger(rest),
        "open-billing" => cmd_wallet::open_billing(rest),
        "doctor" => cmd_wallet::doctor(rest),
        "-V" | "--version" | "version" => {
            args::none("version", rest)?;
            say!("tender {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        other => Err(usage(format!(
            "unknown subcommand `{other}` (`tender --help` lists them)"
        ))),
    }
}
