//! Waybar lamp builder (`one JSON object per line`).

use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};

use crate::antigravity::AntigravityStatus;
use crate::config::Config;
use crate::ledger::WalletSummary;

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

impl Lamp {
    pub fn build(
        agy: &AntigravityStatus,
        wallet: &WalletSummary,
        cfg: &Config,
        now: DateTime<Utc>,
    ) -> Self {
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
        let tooltip = format!("Tender - Nano Banana\n{agy_tip}\n{api_tip}\n{hints}");

        let (text, class) =
            if wallet.exhausted_402 || wallet.saturation_pct >= cfg.api_warn_pct as f64 {
                let txt = if wallet.exhausted_402 {
                    "API $0 LEFT".to_string()
                } else {
                    format!("API ${:.0}/${:.0}", wallet.spent_usd, wallet.deposit_usd)
                };
                (txt, "api-critical")
            } else if wallet.api_active {
                let txt = match (agy.on_cooldown, reset_hhmm.as_deref()) {
                    (true, Some(hhmm)) => {
                        format!(
                            "API ${:.0}/${:.0} · {RESET_GLYPH}{hhmm}",
                            wallet.spent_usd, wallet.deposit_usd
                        )
                    }
                    _ => format!("API ${:.0}/${:.0}", wallet.spent_usd, wallet.deposit_usd),
                };
                (txt, "api-active")
            } else if agy.on_cooldown {
                let hhmm = reset_hhmm.as_deref().unwrap_or("?");
                let txt = if wallet.api_locked {
                    format!("{SPARK} {RESET_GLYPH}{hhmm} · LOCK")
                } else {
                    format!("{SPARK} {RESET_GLYPH}{hhmm}")
                };
                (txt, "cooldown")
            } else if agy.used > 0 {
                let pct_left = if agy.estimated_cap > 0 {
                    (agy.remaining as f64 / agy.estimated_cap as f64) * 100.0
                } else {
                    0.0
                };
                let lock_sfx = if wallet.api_locked { " · LOCK" } else { "" };
                if pct_left < cfg.low_threshold_pct as f64 {
                    let hhmm = reset_hhmm.as_deref().unwrap_or("?");
                    (
                        format!("{SPARK} {} · {hhmm}{lock_sfx}", agy.remaining),
                        "low",
                    )
                } else {
                    (format!("{SPARK} {}{lock_sfx}", agy.remaining), "ok")
                }
            } else if wallet.api_locked {
                (format!("{SPARK} LOCK"), "locked")
            } else {
                (SPARK.to_string(), "idle")
            };

        Self {
            text,
            alt: class.to_string(),
            class: class.to_string(),
            tooltip,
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

    fn base_agy() -> AntigravityStatus {
        AntigravityStatus {
            used: 0,
            estimated_cap: 107,
            remaining: 107,
            window_start: None,
            reset_at: None,
            on_cooldown: false,
            cooldown_model: None,
            last_429_at: None,
            scanned_files: 1,
        }
    }

    fn base_wallet() -> WalletSummary {
        WalletSummary {
            deposit_usd: 100.0,
            spent_usd: 14.2,
            remaining_usd: 85.8,
            saturation_pct: 14.2,
            calls_in_cycle: 10,
            today_spent_usd: 14.2,
            today_calls: 10,
            in_flight_count: 0,
            api_active: false,
            exhausted_402: false,
            api_locked: false,
            recent: Vec::new(),
        }
    }

    #[test]
    fn transitions_across_all_lamp_states() {
        let cfg = Config::default();
        let now = Utc::now();

        let idle = Lamp::build(&base_agy(), &base_wallet(), &cfg, now);
        assert_eq!(idle.class, "idle");
        assert_eq!(idle.text, SPARK);

        let mut agy_ok = base_agy();
        agy_ok.used = 43;
        agy_ok.remaining = 64;
        agy_ok.reset_at = Some(now + chrono::Duration::hours(2));
        let ok = Lamp::build(&agy_ok, &base_wallet(), &cfg, now);
        assert_eq!(ok.class, "ok");
        assert_eq!(ok.text, format!("{SPARK} 64"));

        let mut agy_low = agy_ok.clone();
        agy_low.used = 93;
        agy_low.remaining = 14;
        let low = Lamp::build(&agy_low, &base_wallet(), &cfg, now);
        assert_eq!(low.class, "low");
        assert!(low.text.starts_with(&format!("{SPARK} 14 · ")));

        let mut agy_cd = base_agy();
        agy_cd.used = 107;
        agy_cd.remaining = 0;
        agy_cd.on_cooldown = true;
        agy_cd.reset_at = Some(now + chrono::Duration::hours(2));
        let cd = Lamp::build(&agy_cd, &base_wallet(), &cfg, now);
        assert_eq!(cd.class, "cooldown");
        assert!(cd.text.contains(RESET_GLYPH));

        let mut w_active = base_wallet();
        w_active.api_active = true;
        let active = Lamp::build(&agy_cd, &w_active, &cfg, now);
        assert_eq!(active.class, "api-active");
        assert!(active.text.starts_with("API $14/$100 · "));

        let mut w_crit = base_wallet();
        w_crit.spent_usd = 92.0;
        w_crit.remaining_usd = 8.0;
        w_crit.saturation_pct = 92.0;
        w_crit.api_active = true;
        let crit = Lamp::build(&agy_cd, &w_crit, &cfg, now);
        assert_eq!(crit.class, "api-critical");
        assert_eq!(crit.text, "API $92/$100");
    }
}
