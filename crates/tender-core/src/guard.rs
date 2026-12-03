//! The checks every paid call passes, and the reservation that makes them hold when several
//! processes buy at once.

use anyhow::Result;
use chrono::Utc;

use crate::Ctx;
use crate::antigravity::{AntigravityStatus, TranscriptScanner};
use crate::error::{Kind, coded};
use crate::ledger::{ActiveGuard, State};
use crate::snapshot::{activity, load_wallet};

/// What is about to be bought.
#[derive(Debug, Clone, Copy)]
pub struct Purchase {
    pub est_usd: f64,
    /// The dearest single image in it.
    pub max_item_usd: f64,
    /// Skip the rule that included Antigravity quota goes first.
    pub allow_paid: bool,
}

pub fn scan_antigravity_now(ctx: &Ctx) -> AntigravityStatus {
    let cfg = &ctx.cfg;
    TranscriptScanner::default().scan(
        &ctx.paths.brain_dirs(&cfg.antigravity_brain_dirs),
        Utc::now(),
        cfg.antigravity_window_hours,
        cfg.antigravity_estimated_cap,
    )
}

pub fn check_ultra_guard(agy: &AntigravityStatus, allow_paid: bool) -> Result<()> {
    if !allow_paid && !agy.on_cooldown && agy.remaining > 0 {
        return Err(coded(
            Kind::Refused,
            format!(
                "Antigravity Ultra 5h quota still has ~{} / ~{} included generations available (not on cooldown). Use Antigravity's built-in image-generator subagent first until 429 reset, or pass --allow-paid to spend Gemini API Prepay intentionally (for example, from Claude Code).",
                agy.remaining, agy.estimated_cap
            ),
        ));
    }
    Ok(())
}

fn check_wallet(ctx: &Ctx, buy: &Purchase) -> Result<()> {
    let refuse = |msg: String| Err(coded(Kind::Refused, msg));
    let state = State::load(&ctx.paths.state_file(), &ctx.cfg)?;
    if state.api_locked {
        return refuse(
            "API is locked by tender. Stop and ask the owner to unlock it (Waybar middle-click, or Unlock API in the drawer)."
                .into(),
        );
    }
    if state.exhausted_402_at.is_some() {
        return refuse(
            "Gemini API Prepay balance exhausted (HTTP 402). Stop and ask the owner to add credits and record the top-up."
                .into(),
        );
    }
    if buy.max_item_usd > ctx.cfg.max_single_call_usd {
        return refuse(format!(
            "one image is estimated at ${:.3}, above max_single_call_usd (${:.3})",
            buy.max_item_usd, ctx.cfg.max_single_call_usd
        ));
    }
    let now = Utc::now();
    let act = activity(&ctx.paths, now);
    let (wallet, bad_lines) = load_wallet(ctx, &state, act, now)?;
    if !bad_lines.is_empty() {
        return refuse(format!(
            "ledger.jsonl has {} unreadable line(s), so spend can't be trusted. Ask the owner to run `tender ledger --repair`.",
            bad_lines.len()
        ));
    }
    if act.batches_unreadable > 0 {
        return refuse(format!(
            "{} batch record(s) are unreadable, so spend can't be trusted. Ask the owner to run `tender doctor`.",
            act.batches_unreadable
        ));
    }
    let committed = wallet.spent_usd + act.reserved_usd;
    if committed + buy.est_usd > state.deposit_usd {
        return refuse(format!(
            "this would pass the local Prepay deposit cap: ${:.2} spent + ${:.2} reserved by calls and batches in progress + ~${:.2} for this, of ${:.2}. Stop and ask the owner to top up.",
            wallet.spent_usd, act.reserved_usd, buy.est_usd, state.deposit_usd
        ));
    }
    Ok(())
}

/// Every check, without buying. Used for `--dry-run` and before asking broker for the key.
pub fn check(ctx: &Ctx, buy: &Purchase) -> Result<()> {
    check_wallet(ctx, buy)?;
    if !buy.allow_paid {
        check_ultra_guard(&scan_antigravity_now(ctx), false)?;
    }
    Ok(())
}

/// Every check again, then set the estimate aside under the state lock, so two processes cannot
/// both spend the last of the deposit. Hold the guard until the real cost is in the ledger.
pub fn reserve(ctx: &Ctx, buy: &Purchase) -> Result<ActiveGuard> {
    if !buy.allow_paid {
        check_ultra_guard(&scan_antigravity_now(ctx), false)?;
    }
    let _lock = State::lock(&ctx.paths.state_file())?;
    check_wallet(ctx, buy)?;
    ActiveGuard::acquire(&ctx.paths.active_dir(), buy.est_usd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::job::{BatchJobRecord, save_job_atomic};
    use crate::error::kind_of;
    use crate::ledger::{LedgerEntry, append_ledger_entry};
    use crate::testing::TempDir;

    fn ctx(dir: &TempDir) -> Ctx {
        Ctx {
            paths: crate::paths::Paths::rooted(dir.path()),
            cfg: Default::default(),
        }
    }

    fn buy(est: f64) -> Purchase {
        Purchase {
            est_usd: est,
            max_item_usd: 0.04,
            allow_paid: true,
        }
    }

    fn refused(ctx: &Ctx, b: &Purchase) -> bool {
        let a = check(ctx, b).err().and_then(|e| kind_of(&e));
        let r = reserve(ctx, b).err().and_then(|e| kind_of(&e));
        assert_eq!(a, r, "the free check and the reservation disagree");
        a == Some(Kind::Refused)
    }

    fn set(ctx: &Ctx, f: impl FnOnce(&mut State)) {
        State::update(&ctx.paths.state_file(), &ctx.cfg, f).unwrap();
    }

    #[test]
    fn a_locked_or_exhausted_wallet_refuses() {
        let dir = TempDir::new("guard-lock");
        let c = ctx(&dir);
        assert!(!refused(&c, &buy(0.04)));
        set(&c, |s| s.api_locked = true);
        assert!(refused(&c, &buy(0.04)));
        set(&c, |s| {
            s.api_locked = false;
            s.exhausted_402_at = Some(Utc::now());
        });
        assert!(refused(&c, &buy(0.04)));
    }

    #[test]
    fn the_cap_counts_spend_reservations_batches_and_this_purchase() {
        let dir = TempDir::new("guard-cap");
        let c = ctx(&dir);
        set(&c, |s| s.deposit_usd = 1.0);
        assert!(!refused(&c, &buy(1.0)));
        assert!(refused(&c, &buy(1.01)), "this purchase");

        append_ledger_entry(
            &c.paths.ledger_file(),
            &LedgerEntry {
                cost_usd: 0.4,
                ..LedgerEntry::new(Utc::now(), "nb2.1", "standard")
            },
        )
        .unwrap();
        assert!(refused(&c, &buy(0.61)), "spend");

        let held = reserve(&c, &buy(0.3)).unwrap();
        assert!(refused(&c, &buy(0.31)), "in-flight call");
        drop(held);

        let mut job = BatchJobRecord::sample("b1", "BATCH_STATE_RUNNING");
        job.est_cost_usd = 0.5;
        save_job_atomic(&c.paths.batches_dir(), &job).unwrap();
        assert!(refused(&c, &buy(0.2)), "submitted batch");
        assert!(!refused(&c, &buy(0.05)));
    }

    #[test]
    fn parallel_reservations_never_pass_the_cap() {
        let dir = TempDir::new("guard-race");
        let c = ctx(&dir);
        set(&c, |s| s.deposit_usd = 1.0);
        let got: usize = std::thread::scope(|s| {
            let handles: Vec<_> = (0..12)
                .map(|_| {
                    s.spawn(|| {
                        let g = reserve(&c, &buy(0.3)).ok();
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        usize::from(g.is_some())
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).sum()
        });
        assert_eq!(got, 3);
    }

    #[test]
    fn damaged_records_and_dear_images_refuse() {
        let dir = TempDir::new("guard-bad");
        let c = ctx(&dir);
        let dear = Purchase {
            max_item_usd: 0.51,
            ..buy(0.51)
        };
        assert!(refused(&c, &dear));

        std::fs::create_dir_all(c.paths.batches_dir()).unwrap();
        let rec = c.paths.batches_dir().join("x.json");
        std::fs::write(&rec, "{").unwrap();
        assert!(refused(&c, &buy(0.04)));
        std::fs::remove_file(&rec).unwrap();
        assert!(!refused(&c, &buy(0.04)));

        std::fs::write(c.paths.ledger_file(), "{\"ts\":\"20").unwrap();
        assert!(refused(&c, &buy(0.04)));
        std::fs::remove_file(c.paths.ledger_file()).unwrap();

        std::fs::write(c.paths.state_file(), "{").unwrap();
        assert!(check(&c, &buy(0.04)).is_err());
        assert!(reserve(&c, &buy(0.04)).is_err());
    }

    #[test]
    fn included_quota_goes_first_unless_paid_is_allowed() {
        let dir = TempDir::new("guard-ultra");
        let c = ctx(&dir);
        let b = Purchase {
            allow_paid: false,
            ..buy(0.04)
        };
        assert!(refused(&c, &b));
        assert!(!refused(&c, &buy(0.04)));
    }
}
