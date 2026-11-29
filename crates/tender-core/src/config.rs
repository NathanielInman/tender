//! Configuration model stored in `~/.config/tender/config.toml`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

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
        match std::fs::read_to_string(path) {
            Ok(raw) => toml::from_str(&raw)
                .with_context(|| format!("invalid config at {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading config {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let raw = toml::to_string_pretty(self)?;
        std::fs::write(path, raw)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_config_uses_defaults() {
        let cfg = Config::load(Path::new("/tmp/nonexistent-tender-cfg-9281.toml")).unwrap();
        assert_eq!(cfg.antigravity_window_hours, 5);
        assert_eq!(cfg.antigravity_estimated_cap, 107);
        assert_eq!(cfg.default_model, "gemini-nano-banana-2.1");
        assert!((cfg.default_deposit_usd - 100.0).abs() < 1e-9);
        assert_eq!(cfg.bar.namespace, "waybar");
    }

    #[test]
    fn partial_toml_keeps_defaults() {
        let tmp = std::env::temp_dir().join("tender_partial_cfg_test.toml");
        std::fs::write(&tmp, "antigravity_estimated_cap = 120\napi_warn_pct = 90\n").unwrap();
        let cfg = Config::load(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(cfg.antigravity_estimated_cap, 120);
        assert_eq!(cfg.api_warn_pct, 90);
        assert_eq!(cfg.default_model, "gemini-nano-banana-2.1");
        assert_eq!(cfg.bar.namespace, "waybar");
    }
}
