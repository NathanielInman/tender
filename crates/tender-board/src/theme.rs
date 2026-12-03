//! Drawer CSS loading plus optional Waybar palette and font inheritance.

use gtk::gdk::Display;
use std::cell::RefCell;
use tender_core::config::Config;
use tender_core::paths::Paths;
use tender_core::waybar::{self, BarTheme};

pub const STYLE_CSS: &str = include_str!("style.css");

fn solid_panel_bg(color: &str) -> String {
    let trimmed = color.trim();
    if let Some(inner) = trimmed
        .strip_prefix("rgba(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 3 {
            return format!("rgba({}, {}, {}, 0.96)", parts[0], parts[1], parts[2]);
        }
    }
    trimmed.to_string()
}

fn waybar_overrides(theme: &BarTheme, cfg: &Config) -> String {
    let mut lines = Vec::new();
    if let Some(bg) = &theme.background {
        lines.push(format!("@define-color td_panel {};", solid_panel_bg(bg)));
    }
    if let Some(fg) = &theme.foreground {
        lines.push(format!("@define-color td_fg {fg};"));
    }
    if let Some(hover) = &theme.hover {
        lines.push(format!("@define-color td_tile_hover {hover};"));
    }
    if let Some(accent) = cfg.theme_sync.accent.as_deref() {
        lines.push(format!("@define-color td_accent {accent};"));
    } else if let Some(frost) = theme
        .colors
        .get("frost")
        .or_else(|| theme.colors.get("cyan"))
    {
        lines.push(format!("@define-color td_accent {frost};"));
    }
    if let Some(ok) = theme.colors.get("ok").or_else(|| theme.colors.get("green")) {
        lines.push(format!("@define-color td_ok {ok};"));
    }
    if let Some(warn) = theme
        .colors
        .get("held")
        .or_else(|| theme.colors.get("yellow"))
    {
        lines.push(format!("@define-color td_held {warn};"));
    }
    if let Some(orange) = theme.colors.get("orange") {
        lines.push(format!("@define-color td_orange {orange};"));
    }
    if let Some(blue) = theme.colors.get("blue") {
        lines.push(format!("@define-color td_blue {blue};"));
    }
    if let Some(bad) = theme.colors.get("bad").or_else(|| theme.colors.get("red")) {
        lines.push(format!("@define-color td_bad {bad};"));
    }
    let font = cfg.theme_sync.font.as_deref().or(theme.font.as_deref());
    if let Some(f) = font
        && !f.is_empty()
    {
        // Unquoted, a name that starts with a digit is not valid CSS.
        let name: String = f
            .chars()
            .filter(|c| !matches!(c, '"' | '\\' | '\n'))
            .collect();
        lines.push(format!(
            "window.tender, window.tender * {{ font-family: \"{name}\"; }}"
        ));
    }
    lines.join("\n")
}

thread_local! {
    /// What `apply` installed last time, so applying again replaces instead of piling up.
    static INSTALLED: RefCell<Vec<gtk::CssProvider>> = const { RefCell::new(Vec::new()) };
}

/// Install the built-in stylesheet plus Waybar and user overrides on the default display.
pub fn apply(cfg: &Config, paths: &Paths) {
    let Some(display) = Display::default() else {
        return;
    };
    let app = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION;
    let mut sheets = vec![(STYLE_CSS.to_string(), app)];
    if cfg.theme_sync.from == "waybar"
        && let Some(wb) = waybar::load_theme()
    {
        sheets.push((waybar_overrides(&wb, cfg), app + 1));
    }
    if let Ok(raw) = std::fs::read_to_string(paths.style_file()) {
        sheets.push((raw, gtk::STYLE_PROVIDER_PRIORITY_USER));
    }

    let new: Vec<gtk::CssProvider> = sheets
        .into_iter()
        .filter(|(css, _)| !css.is_empty())
        .map(|(css, priority)| {
            let p = gtk::CssProvider::new();
            p.load_from_string(&css);
            gtk::style_context_add_provider_for_display(&display, &p, priority);
            p
        })
        .collect();
    for old in INSTALLED.replace(new) {
        gtk::style_context_remove_provider_for_display(&display, &old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts_are_quoted_and_cannot_break_out() {
        let css = |font: &str| {
            let mut cfg = Config::default();
            cfg.theme_sync.font = Some(font.into());
            waybar_overrides(&BarTheme::default(), &cfg)
        };
        assert!(css("0xProto Nerd Font").contains("font-family: \"0xProto Nerd Font\";"));
        assert_eq!(css("x\"; } * { color: red").matches('"').count(), 2);
    }
}
