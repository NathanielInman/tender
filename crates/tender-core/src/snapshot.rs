//! One reading of everything the CLI, the Waybar lamp and the drawer show, so they cannot
//! disagree and none of them can mistake a damaged file for a healthy wallet.

use anyhow::Result;
use chrono::{DateTime, Utc};

use crate::Ctx;
use crate::antigravity::{AntigravityStatus, TranscriptScanner};
use crate::batch::job::count_batches;
use crate::credits::{CreditsState, ServiceView, Spend, load_spends, views};
use crate::ledger::{Activity, Ledger, State, WalletSummary, live_markers, summarize_wallet};
use crate::paths::Paths;

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub agy: AntigravityStatus,
    pub state: State,
    pub wallet: WalletSummary,
    /// Things the owner should fix. Paid calls are refused while any is present.
    pub problems: Vec<String>,
    /// Monthly credit services from `[credits.*]`, in drawer order.
    pub credits: Vec<ServiceView>,
    /// Credits reported spent at those services (`tender credits spend`), oldest first.
    pub spends: Vec<Spend>,
    /// Damaged credit files. Shown, but they never stop a paid image call.
    pub credit_problems: Vec<String>,
}

/// Credit services as of `now`. A damaged file is reported, not fatal.
pub fn load_credits(ctx: &Ctx, now: DateTime<Utc>) -> (Vec<ServiceView>, Vec<Spend>, Vec<String>) {
    let mut problems = Vec::new();
    let state = CreditsState::load(&ctx.paths.credits_file()).unwrap_or_else(|e| {
        problems.push(format!("{e:#}"));
        CreditsState::default()
    });
    let (spends, bad) = load_spends(&ctx.paths.credits_ledger_file()).unwrap_or_else(|e| {
        problems.push(format!("{e:#}"));
        (Vec::new(), 0)
    });
    if bad > 0 {
        problems.push(format!("credits-ledger.jsonl has {bad} unreadable line(s)"));
    }
    (views(&ctx.cfg, &state, &spends, now), spends, problems)
}

pub fn activity(paths: &Paths, now: DateTime<Utc>) -> Activity {
    let (in_flight, marker_usd) = live_markers(&paths.active_dir());
    let mut act = count_batches(&paths.batches_dir(), now);
    act.in_flight = in_flight;
    act.reserved_usd += marker_usd;
    act
}

pub fn load_wallet(
    ctx: &Ctx,
    state: &State,
    act: Activity,
    now: DateTime<Utc>,
) -> Result<(WalletSummary, Vec<usize>)> {
    let led = Ledger::load(&ctx.paths.ledger_file())?;
    Ok((
        summarize_wallet(state, &led.entries, &ctx.cfg, now, act),
        led.bad_lines,
    ))
}

impl Snapshot {
    /// Fails when state or the ledger cannot be read at all.
    pub fn load(ctx: &Ctx, scanner: &mut TranscriptScanner, now: DateTime<Utc>) -> Result<Self> {
        let cfg = &ctx.cfg;
        let agy = scanner.scan(
            &ctx.paths.brain_dirs(&cfg.antigravity_brain_dirs),
            now,
            cfg.antigravity_window_hours,
            cfg.antigravity_estimated_cap,
        );
        let state = State::load(&ctx.paths.state_file(), cfg)?;
        let act = activity(&ctx.paths, now);
        let (wallet, bad_lines) = load_wallet(ctx, &state, act, now)?;
        let mut problems = Vec::new();
        if !bad_lines.is_empty() {
            problems.push(format!(
                "ledger.jsonl has {} unreadable line(s); run `tender ledger --repair`",
                bad_lines.len()
            ));
        }
        if act.batches_unreadable > 0 {
            problems.push(format!(
                "{} batch record(s) are unreadable; run `tender doctor`",
                act.batches_unreadable
            ));
        }
        let (credits, spends, credit_problems) = load_credits(ctx, now);
        Ok(Self {
            agy,
            state,
            wallet,
            problems,
            credits,
            spends,
            credit_problems,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn damage_is_an_error_or_a_problem_never_a_healthy_default() {
        let dir = TempDir::new("snap");
        let ctx = Ctx {
            paths: Paths::rooted(dir.path()),
            cfg: Default::default(),
        };
        let load = || Snapshot::load(&ctx, &mut TranscriptScanner::default(), Utc::now());
        assert!(load().unwrap().problems.is_empty());

        std::fs::create_dir_all(ctx.paths.batches_dir()).unwrap();
        std::fs::write(ctx.paths.ledger_file(), "{\"ts\":\n").unwrap();
        std::fs::write(ctx.paths.batches_dir().join("x.json"), "{").unwrap();
        assert_eq!(load().unwrap().problems.len(), 2);

        std::fs::write(ctx.paths.state_file(), "{\"api_locked\":true,").unwrap();
        assert!(load().is_err());
    }
}
