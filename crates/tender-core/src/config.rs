//! Configuration model stored in `~/.config/tender/config.toml`.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeSyncConfig {
    /// `"waybar"` reads palette and font from `~/.config/waybar/style.css`; `"none"` keeps built-in CSS.
    pub from: String,
    pub font: Option<String>,
    pub accent: Option<String>,
}

impl Default for ThemeSyncConfig {
    fn default() -> Self {
        Self {
            from: "waybar".to_string(),
            font: None,
            accent: None,
        }
    }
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
        Ok(())
    }
}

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
        ] {
            std::fs::write(&p, bad).unwrap();
            assert!(Config::load(&p).is_err(), "accepted: {bad}");
        }
    }
}
