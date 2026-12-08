//! Configuration model stored in `~/.config/tender/config.toml`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Larger than any real Prepay balance; keeps sums finite.
pub const MAX_DEPOSIT_USD: f64 = 1_000_000.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarConfig {
    /// Layer-shell namespace of the bar itself (queried via `bar-anchor`).
    pub namespace: String,
    pub drawer_width: i32,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            namespace: "waybar".to_string(),
            drawer_width: 388,
        }
    }
}

/// `[theme_sync]`: the drawer's font. The drawer has the look every bar-anchor drawer shares; its
/// `from` and `accent` keys, which once followed Waybar's colors, are ignored (unknown keys here
/// are allowed, so old configs still load).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeSyncConfig {
    /// The drawer's font family; unset keeps the shared drawer font.
    pub font: Option<String>,
}

/// What one credit costs to use, shown as "about N of these left".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CostConfig {
    pub label: String,
    pub credits: u64,
}

/// What lights the lamp: a watched service running out, or one being ready to use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyMode {
    /// Yellow or red while a watched service is empty, listing each one and its wait.
    #[default]
    Empty,
    /// Green while a watched service has something left, gray once all of them are spent.
    Full,
}

/// Which of a service's meters can make it count as empty (and light the lamp).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertOn {
    /// Credits at or below `empty_below`, or no downloads left.
    #[default]
    Both,
    /// Only credits at or below `empty_below`.
    Credits,
    /// Only no downloads left (Suno, whose song credits always outlast its downloads).
    Downloads,
}

impl AlertOn {
    pub fn credits(self) -> bool {
        matches!(self, AlertOn::Both | AlertOn::Credits)
    }

    pub fn downloads(self) -> bool {
        matches!(self, AlertOn::Both | AlertOn::Downloads)
    }
}

/// One subscription that refills credits every month: `[credits.<key>]` in config.toml.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CreditConfig {
    /// Shown in the drawer. Defaults to a name for the known keys, else the key.
    pub name: Option<String>,
    /// How the balance is read: `elevenlabs` and `meshy` read the API through broker, `manual`
    /// waits for `tender credits set`. Defaults to the key when it is one of those.
    pub reader: Option<String>,
    /// Drawer section: `audio`, `3d`, `images`, `video`, `text` or anything else.
    pub group: Option<String>,
    pub plan: Option<String>,
    /// Credits each month. The API's own limit wins when a reading has one.
    pub allowance: Option<u64>,
    /// Download credits each month (Suno), when the plan meters downloads separately.
    pub downloads: Option<u64>,
    /// Day of the month the credits come back (1-31; past a month's end means its last day).
    /// Unset means unknown: tender learns it from the first refill it sees.
    pub reset_day: Option<u8>,
    /// `HH:MM` on that day.
    pub reset_time: String,
    /// `local` or `utc`: the clock `reset_time` is read on.
    pub reset_tz: String,
    /// At or below this many credits the service counts as empty (the cheapest useful job).
    pub empty_below: u64,
    /// `both`, `credits` or `downloads`: which meter running out counts as empty.
    pub alert_on: AlertOn,
    /// Usage or billing page opened from the drawer.
    pub url: Option<String>,
    pub costs: Vec<CostConfig>,
}

impl Default for CreditConfig {
    fn default() -> Self {
        Self {
            name: None,
            reader: None,
            group: None,
            plan: None,
            allowance: None,
            downloads: None,
            reset_day: None,
            reset_time: "00:00".to_string(),
            reset_tz: "local".to_string(),
            empty_below: 0,
            alert_on: AlertOn::Both,
            url: None,
            costs: Vec::new(),
        }
    }
}

pub const READERS: [&str; 3] = ["elevenlabs", "meshy", "manual"];

impl CreditConfig {
    pub fn reader(&self, key: &str) -> &str {
        match self.reader.as_deref() {
            Some(r) => r,
            None if READERS.contains(&key) => READERS
                .iter()
                .find(|r| **r == key)
                .copied()
                .unwrap_or("manual"),
            None => "manual",
        }
    }

    pub fn name(&self, key: &str) -> String {
        if let Some(n) = &self.name {
            return n.clone();
        }
        match key {
            "elevenlabs" => "ElevenLabs".into(),
            "meshy" => "Meshy".into(),
            "suno" => "Suno".into(),
            other => {
                let mut c = other.chars();
                c.next()
                    .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or_default()
            }
        }
    }

    pub fn group(&self, key: &str) -> String {
        if let Some(g) = &self.group {
            return g.clone();
        }
        match key {
            "elevenlabs" | "suno" => "audio".into(),
            "meshy" => "3d".into(),
            _ => "other".into(),
        }
    }

    pub fn is_utc(&self) -> bool {
        self.reset_tz.eq_ignore_ascii_case("utc")
    }

    /// `reset_time` as hours and minutes. Validated on load.
    pub fn reset_hm(&self) -> (u32, u32) {
        parse_hm(&self.reset_time).unwrap_or((0, 0))
    }

    fn validate(&self, key: &str) -> Result<()> {
        let at = |what: &str| format!("[credits.{key}] {what}");
        if !key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
            || key.is_empty()
        {
            bail!("[credits.{key}]: keys are lower case letters, digits, - and _");
        }
        if let Some(r) = &self.reader
            && !READERS.contains(&r.as_str())
        {
            bail!(
                "{}",
                at(&format!("reader must be one of {}", READERS.join(", ")))
            );
        }
        if let Some(d) = self.reset_day
            && !(1..=31).contains(&d)
        {
            bail!("{}", at("reset_day must be between 1 and 31"));
        }
        if parse_hm(&self.reset_time).is_none() {
            bail!("{}", at("reset_time must be HH:MM, like \"00:49\""));
        }
        if !self.is_utc() && !self.reset_tz.eq_ignore_ascii_case("local") {
            bail!("{}", at("reset_tz must be \"local\" or \"utc\""));
        }
        if self.costs.iter().any(|c| c.credits == 0) {
            bail!("{}", at("a cost must be at least 1 credit"));
        }
        Ok(())
    }
}

pub fn parse_hm(raw: &str) -> Option<(u32, u32)> {
    let (h, m) = raw.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub antigravity_window_hours: u64,
    pub antigravity_estimated_cap: u32,
    pub low_threshold_pct: u8,
    pub api_active_hold_secs: u64,
    pub api_warn_pct: u8,
    pub default_model: String,
    pub default_deposit_usd: f64,
    pub max_single_call_usd: f64,
    pub billing_url: String,
    pub antigravity_brain_dirs: Vec<String>,
    pub bar: BarConfig,
    pub theme_sync: ThemeSyncConfig,
    /// How often `tender bar` reads balances through a broker grant that is already live.
    /// It never asks for one; 0 turns these reads off.
    pub credit_read_every_mins: u64,
    /// An empty service whose refill is further away than this turns the lamp red.
    pub credit_long_wait_days: u64,
    /// `empty` (the default) or `full`: see [`NotifyMode`].
    pub notify_mode: NotifyMode,
    /// Services the lamp leaves out: `antigravity` or a `[credits.<key>]` key. The drawer still
    /// shows them.
    pub notify_exclude: Vec<String>,
    pub credits: BTreeMap<String, CreditConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            antigravity_window_hours: 5,
            antigravity_estimated_cap: 107,
            low_threshold_pct: 20,
            api_active_hold_secs: 600,
            api_warn_pct: 85,
            default_model: "gemini-nano-banana-2.1".to_string(),
            default_deposit_usd: 100.0,
            max_single_call_usd: 0.50,
            billing_url: "https://aistudio.google.com/billing".to_string(),
            antigravity_brain_dirs: Vec::new(),
            bar: BarConfig::default(),
            theme_sync: ThemeSyncConfig::default(),
            credit_read_every_mins: 15,
            credit_long_wait_days: 7,
            notify_mode: NotifyMode::Empty,
            notify_exclude: Vec::new(),
            credits: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Load configuration from `path`, returning `Config::default()` if the file does not exist.
    pub fn load(path: &Path) -> Result<Self> {
        let cfg: Self = match std::fs::read_to_string(path) {
            Ok(raw) => toml::from_str(&raw)
                .with_context(|| format!("invalid config at {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                return Err(e).with_context(|| format!("reading config {}", path.display()));
            }
        };
        cfg.validate()
            .with_context(|| format!("invalid config at {}", path.display()))?;
        Ok(cfg)
    }

    /// Reject values that would switch a spending check off (`nan` compares false to everything).
    fn validate(&self) -> Result<()> {
        if !(0.0..=MAX_DEPOSIT_USD).contains(&self.default_deposit_usd) {
            bail!("default_deposit_usd must be between 0 and {MAX_DEPOSIT_USD}");
        }
        if !(self.max_single_call_usd > 0.0 && self.max_single_call_usd <= MAX_DEPOSIT_USD) {
            bail!("max_single_call_usd must be above 0 and at most {MAX_DEPOSIT_USD}");
        }
        if !(1..=168).contains(&self.antigravity_window_hours) {
            bail!("antigravity_window_hours must be between 1 and 168");
        }
        if self.low_threshold_pct > 100 || self.api_warn_pct > 100 {
            bail!("low_threshold_pct and api_warn_pct must be at most 100");
        }
        for (key, c) in &self.credits {
            c.validate(key)?;
        }
        for key in &self.notify_exclude {
            if key != ANTIGRAVITY && !self.credits.contains_key(key) {
                let mut known = vec![ANTIGRAVITY.to_string()];
                known.extend(self.credits.keys().cloned());
                bail!(
                    "notify_exclude: no service \"{key}\" (known: {})",
                    known.join(", ")
                );
            }
        }
        Ok(())
    }

    /// Whether the lamp watches this service (`antigravity` or a credit key).
    pub fn watches(&self, key: &str) -> bool {
        !self.notify_exclude.iter().any(|k| k == key)
    }
}

/// The key `notify_exclude` uses for the Antigravity 5h quota.
pub const ANTIGRAVITY: &str = "antigravity";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn missing_config_uses_defaults() {
        let dir = TempDir::new("cfg-missing");
        let cfg = Config::load(&dir.path().join("config.toml")).unwrap();
        assert_eq!(cfg.antigravity_window_hours, 5);
        assert_eq!(cfg.antigravity_estimated_cap, 107);
        assert_eq!(cfg.default_model, "gemini-nano-banana-2.1");
        assert!((cfg.default_deposit_usd - 100.0).abs() < 1e-9);
        assert_eq!(cfg.bar.namespace, "waybar");
    }

    #[test]
    fn partial_toml_keeps_defaults() {
        let dir = TempDir::new("cfg-partial");
        let tmp = dir.path().join("config.toml");
        std::fs::write(&tmp, "antigravity_estimated_cap = 120\napi_warn_pct = 90\n").unwrap();
        let cfg = Config::load(&tmp).unwrap();
        assert_eq!(cfg.antigravity_estimated_cap, 120);
        assert_eq!(cfg.api_warn_pct, 90);
        assert_eq!(cfg.default_model, "gemini-nano-banana-2.1");
        assert_eq!(cfg.bar.namespace, "waybar");
    }

    #[test]
    fn values_that_would_disable_a_cap_are_rejected() {
        let dir = TempDir::new("cfg-bad");
        let p = dir.path().join("config.toml");
        for bad in [
            "default_deposit_usd = nan",
            "default_deposit_usd = -1.0",
            "default_deposit_usd = inf",
            "max_single_call_usd = nan",
            "max_single_call_usd = 0.0",
            "antigravity_window_hours = 0",
            "api_warn_pct = 250",
            "not toml at all",
            "[credits.meshy]\nreset_day = 0",
            "[credits.meshy]\nreset_day = 32",
            "[credits.meshy]\nreset_time = \"25:00\"",
            "[credits.meshy]\nreset_tz = \"mars\"",
            "[credits.meshy]\nreader = \"guess\"",
            "[credits.meshy]\nreset_dya = 12",
            "[credits.meshy]\nalert_on = \"never\"",
            "notify_mode = \"loud\"",
            "notify_exclude = [\"meshy\"]",
            "[credits.Meshy]\nreset_day = 12",
        ] {
            std::fs::write(&p, bad).unwrap();
            assert!(Config::load(&p).is_err(), "accepted: {bad}");
        }
    }

    #[test]
    fn notify_mode_and_exclusions_read_from_toml() {
        let dir = TempDir::new("cfg-notify");
        let tmp = dir.path().join("config.toml");
        std::fs::write(
            &tmp,
            "notify_mode = \"full\"\nnotify_exclude = [\"antigravity\", \"suno\"]\n\n[credits.suno]\n",
        )
        .unwrap();
        let cfg = Config::load(&tmp).unwrap();
        assert_eq!(cfg.notify_mode, NotifyMode::Full);
        assert!(!cfg.watches("antigravity"));
        assert!(!cfg.watches("suno"));
        assert!(cfg.watches("meshy"));
    }

    #[test]
    fn the_retired_theme_keys_still_load() {
        let dir = TempDir::new("cfg-theme");
        let tmp = dir.path().join("config.toml");
        std::fs::write(
            &tmp,
            "[theme_sync]\nfrom = \"waybar\"\naccent = \"#88c0d0\"\nfont = \"Iosevka\"\n",
        )
        .unwrap();
        let cfg = Config::load(&tmp).unwrap();
        assert_eq!(cfg.theme_sync.font.as_deref(), Some("Iosevka"));
    }

    #[test]
    fn credit_services_read_from_toml() {
        let dir = TempDir::new("cfg-credits");
        let p = dir.path().join("config.toml");
        std::fs::write(
            &p,
            "[credits.meshy]\nallowance = 3000\nreset_day = 12\n\n[credits.elevenlabs]\nreset_day = 28\nreset_time = \"00:49\"\nreset_tz = \"utc\"\ncosts = [{ label = \"one-shot\", credits = 11 }]\n\n[credits.suno]\ndownloads = 60\nalert_on = \"downloads\"\n",
        )
        .unwrap();
        let cfg = Config::load(&p).unwrap();
        let m = &cfg.credits["meshy"];
        assert_eq!(m.reset_day, Some(12));
        assert_eq!(m.reset_hm(), (0, 0));
        assert_eq!(m.reader("meshy"), "meshy");
        assert_eq!(m.group("meshy"), "3d");
        let e = &cfg.credits["elevenlabs"];
        assert!(e.is_utc());
        assert_eq!(e.reset_hm(), (0, 49));
        assert_eq!(e.costs[0].credits, 11);
        assert_eq!(cfg.credits["suno"].reader("suno"), "manual");
        assert_eq!(cfg.credits["suno"].alert_on, AlertOn::Downloads);
        assert_eq!(e.alert_on, AlertOn::Both);
        assert_eq!(cfg.notify_mode, NotifyMode::Empty);
        assert!(cfg.watches("antigravity"));
        assert_eq!(cfg.credits["suno"].name("suno"), "Suno");
    }
}
