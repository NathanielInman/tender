//! Waybar lamp builder (`one JSON object per line`).

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::ledger::WalletSummary;
use crate::snapshot::Snapshot;

/// Monochrome spark glyph (Nerd Font `nf-md-star_four_points`, `U+F0AE2`) and reset loop (`nf-md-refresh`, `U+F0450`).
pub const SPARK: &str = "\u{f0ae2}";
pub const RESET_GLYPH: &str = "\u{f0450}";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lamp {
    pub text: String,
    pub alt: String,
    pub class: String,
    pub tooltip: String,
}

pub fn format_local_hhmm(ts: DateTime<Utc>) -> String {
    ts.with_timezone(&Local).format("%H:%M").to_string()
}

pub fn format_duration_hm(secs: i64) -> String {
    let s = secs.max(0);
    let h = s / 3600;
    let m = (s % 3600) / 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// What the lamp, the drawer's chip and its banner all say. One order, decided here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Error,
    ApiCritical,
    ApiActive,
    Cooldown,
    Low,
    Ok,
    Locked,
    Idle,
}

impl Level {
    pub const ALL: [Level; 8] = [
        Level::Error,
        Level::ApiCritical,
        Level::ApiActive,
        Level::Cooldown,
        Level::Low,
        Level::Ok,
        Level::Locked,
        Level::Idle,
    ];

    pub fn of(snap: &Snapshot, cfg: &Config) -> Self {
        let (agy, wallet) = (&snap.agy, &snap.wallet);
        if !snap.problems.is_empty() {
            Level::Error
        } else if wallet.is_critical(cfg) {
            Level::ApiCritical
        } else if wallet.api_active {
            Level::ApiActive
        } else if agy.on_cooldown {
            Level::Cooldown
        } else if agy.used > 0 {
            if agy.is_low(cfg.low_threshold_pct) {
                Level::Low
            } else {
                Level::Ok
            }
        } else if wallet.api_locked {
            Level::Locked
        } else {
            Level::Idle
        }
    }

    pub fn class(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::ApiCritical => "api-critical",
            Level::ApiActive => "api-active",
            Level::Cooldown => "cooldown",
            Level::Low => "low",
            Level::Ok => "ok",
            Level::Locked => "locked",
            Level::Idle => "idle",
        }
    }
}

/// Batches that still need something, or `None`.
pub fn batch_line(wallet: &WalletSummary) -> Option<String> {
    let a = &wallet.activity;
    let parts: Vec<String> = [
        (a.batches_running, "running"),
        (a.batches_ready, "ready to collect"),
        (a.batches_unresolved, "with an unknown submit outcome"),
        (a.batches_stale, "past their deadline"),
    ]
    .iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect();
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "Batches: {} (~${:.2} reserved)",
        parts.join(", "),
        a.reserved_usd
    ))
}

impl Lamp {
    pub fn build(snap: &Snapshot, cfg: &Config, now: DateTime<Utc>) -> Self {
        let (agy, wallet) = (&snap.agy, &snap.wallet);
        let reset_hhmm = agy.reset_at.map(format_local_hhmm);
        let agy_tip = if agy.on_cooldown {
            let r_str = agy
                .reset_at
                .map(|r| {
                    format!(
                        "{} ({})",
                        format_local_hhmm(r),
                        format_duration_hm((r - now).num_seconds())
                    )
                })
                .unwrap_or_else(|| "unknown".into());
            format!(
                "Antigravity 5h (NB2): 0 / ~{} left · ON RESET until {r_str}",
                agy.estimated_cap
            )
        } else if agy.used > 0 {
            let r_str = agy
                .reset_at
                .map(|r| {
                    format!(
                        " · rolls {} ({})",
                        format_local_hhmm(r),
                        format_duration_hm((r - now).num_seconds())
                    )
                })
                .unwrap_or_default();
            format!(
                "Antigravity 5h (NB2): ~{} / ~{} left ({} used){r_str}",
                agy.remaining, agy.estimated_cap, agy.used
            )
        } else {
            format!(
                "Antigravity 5h (NB2): ~{} / ~{} left (idle)",
                agy.remaining, agy.estimated_cap
            )
        };

        let lock_word = if wallet.api_locked {
            "LOCKED"
        } else {
            "unlocked"
        };
        let api_tip = if wallet.exhausted_402 {
            format!(
                "Gemini API Prepay: EXHAUSTED (HTTP 402) · ${:.2} / ${:.2} · {lock_word}",
                wallet.spent_usd, wallet.deposit_usd
            )
        } else {
            format!(
                "Gemini API Prepay ({}): ${:.2} / ${:.2} ({:.0}% used, ${:.2} left) · {lock_word}",
                cfg.default_model,
                wallet.spent_usd,
                wallet.deposit_usd,
                wallet.saturation_pct,
                wallet.remaining_usd
            )
        };

        let hints = "L-click drawer · M-click lock/unlock API · R-click billing";
        let mut tip = vec!["Tender - Nano Banana".to_string(), agy_tip, api_tip];
        tip.extend(batch_line(wallet));
        tip.extend(snap.problems.iter().cloned());
        tip.push(hints.to_string());
        let tooltip = tip.join("\n");

        let api_amount = format!("API ${:.0}/${:.0}", wallet.spent_usd, wallet.deposit_usd);
        let level = Level::of(snap, cfg);
        let text = match level {
            Level::Error => format!("{SPARK} !"),
            Level::ApiCritical if wallet.exhausted_402 => "API $0 LEFT".to_string(),
            Level::ApiCritical => api_amount,
            Level::ApiActive => match (agy.on_cooldown, reset_hhmm.as_deref()) {
                (true, Some(hhmm)) => format!("{api_amount} · {RESET_GLYPH}{hhmm}"),
                _ => api_amount,
            },
            Level::Cooldown => format!(
                "{SPARK} {RESET_GLYPH}{}",
                reset_hhmm.as_deref().unwrap_or("?")
            ),
            Level::Low => format!(
                "{SPARK} {} · {}",
                agy.remaining,
                reset_hhmm.as_deref().unwrap_or("?")
            ),
            Level::Ok => format!("{SPARK} {}", agy.remaining),
            Level::Locked => format!("{SPARK} LOCK"),
            Level::Idle => SPARK.to_string(),
        };
        // The kill switch has to show whatever else is going on.
        let text = if wallet.api_locked && level != Level::Locked {
            format!("{text} · LOCK")
        } else {
            text
        };

        Self {
            text,
            alt: level.class().to_string(),
            class: level.class().to_string(),
            tooltip,
        }
    }

    /// State could not be read: say so instead of showing a healthy default.
    pub fn error(err: &anyhow::Error) -> Self {
        Self {
            text: format!("{SPARK} !"),
            alt: Level::Error.class().to_string(),
            class: Level::Error.class().to_string(),
            tooltip: format!(
                "Tender - cannot read its state\n{err:#}\nPaid calls are refused until this is fixed (`tender doctor`)"
            ),
        }
    }

    /// Waybar reads custom tooltips as Pango markup: escape XML entities and bold the first line.
    pub fn with_pango_tooltip(mut self) -> Self {
        let esc = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let mut lines = self.tooltip.lines();
        let first = lines
            .next()
            .map(|l| format!("<b>{}</b>", esc(l)))
            .unwrap_or_default();
        let rest: Vec<String> = lines.map(esc).collect();
        self.tooltip = std::iter::once(first)
            .chain(rest)
            .collect::<Vec<_>>()
            .join("\n");
        self
    }

    pub fn to_json_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            format!(r#"{{"text":"{SPARK}","alt":"error","class":"error","tooltip":"json error"}}"#)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::antigravity::AntigravityStatus;
    use crate::ledger::{Activity, State, summarize_wallet};

    fn base() -> Snapshot {
        let now = Utc::now();
        let state = State::default();
        Snapshot {
            agy: AntigravityStatus {
                used: 0,
                estimated_cap: 107,
                remaining: 107,
                window_start: None,
                reset_at: None,
                on_cooldown: false,
                cooldown_model: None,
                last_429_at: None,
                scanned_files: 1,
            },
            wallet: summarize_wallet(&state, &[], &Config::default(), now, Activity::default()),
            state,
            problems: Vec::new(),
        }
    }

    fn all_levels() -> Vec<(Level, Snapshot, &'static str)> {
        let reset = Some(Utc::now() + chrono::Duration::hours(2));
        let with = |f: &dyn Fn(&mut Snapshot)| {
            let mut s = base();
            f(&mut s);
            s
        };
        let used = |s: &mut Snapshot, n: u32| {
            s.agy.used = n;
            s.agy.remaining = 107 - n;
            s.agy.reset_at = reset;
        };
        let cooldown = |s: &mut Snapshot| {
            used(s, 107);
            s.agy.on_cooldown = true;
        };
        vec![
            (Level::Idle, base(), ""),
            (Level::Locked, with(&|s| s.wallet.api_locked = true), "LOCK"),
            (Level::Ok, with(&|s| used(s, 43)), "64"),
            (Level::Low, with(&|s| used(s, 93)), "14 · "),
            (Level::Cooldown, with(&cooldown), RESET_GLYPH),
            (
                Level::ApiActive,
                with(&|s| {
                    cooldown(s);
                    s.wallet.api_active = true;
                }),
                "API $0/$100 · ",
            ),
            (
                Level::ApiCritical,
                with(&|s| {
                    s.wallet.api_active = true;
                    s.wallet.saturation_pct = 92.0;
                    s.wallet.spent_usd = 92.0;
                }),
                "API $92/$100",
            ),
            (
                Level::ApiCritical,
                with(&|s| s.wallet.exhausted_402 = true),
                "API $0 LEFT",
            ),
            (
                Level::Error,
                with(&|s| {
                    s.problems.push("ledger <damaged>".into());
                    s.wallet.exhausted_402 = true;
                }),
                "!",
            ),
        ]
    }

    #[test]
    fn every_level_has_its_class_and_text() {
        let cfg = Config::default();
        for (level, snap, text) in all_levels() {
            let lamp = Lamp::build(&snap, &cfg, Utc::now());
            assert_eq!(lamp.class, level.class());
            assert!(lamp.text.contains(text), "{level:?}: {}", lamp.text);
        }
    }

    #[test]
    fn a_lock_always_shows() {
        let cfg = Config::default();
        for (level, mut snap, _) in all_levels() {
            snap.wallet.api_locked = true;
            let lamp = Lamp::build(&snap, &cfg, Utc::now());
            assert!(lamp.text.contains("LOCK"), "{level:?}: {}", lamp.text);
        }
    }

    #[test]
    fn batches_waiting_to_be_collected_are_named_in_the_tooltip() {
        let mut snap = base();
        snap.wallet.activity.batches_ready = 2;
        let lamp = Lamp::build(&snap, &Config::default(), Utc::now());
        assert_eq!(lamp.class, "idle");
        assert!(lamp.tooltip.contains("2 ready to collect"));
    }

    #[test]
    fn tooltips_are_valid_markup() {
        let mut snap = base();
        snap.problems.push("a <b> & c".into());
        let lamp = Lamp::build(&snap, &Config::default(), Utc::now()).with_pango_tooltip();
        assert!(lamp.tooltip.contains("a &lt;b&gt; &amp; c"));
        assert!(lamp.tooltip.starts_with("<b>Tender"));
        let err = Lamp::error(&anyhow::anyhow!("bad <json>")).with_pango_tooltip();
        assert_eq!(err.class, "error");
        assert!(err.tooltip.contains("&lt;json&gt;"));
    }

    #[test]
    fn countdowns_never_go_negative() {
        assert_eq!(format_duration_hm(-90), "0m");
        assert_eq!(format_duration_hm(3661), "1h 1m");
    }
}
