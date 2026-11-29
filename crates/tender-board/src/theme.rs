//! Drawer CSS loading plus optional Waybar palette and font inheritance.

use gtk::gdk::Display;
use tender_core::config::Config;
use tender_core::paths;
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
        lines.push(format!(
            "window.tender, window.tender * {{ font-family: {f}; }}"
        ));
    }
    lines.join("\n")
}

/// Install the built-in stylesheet plus Waybar and user overrides on the default display.
pub fn apply(cfg: &Config) {
    let Some(display) = Display::default() else {
        return;
    };

    let base = gtk::CssProvider::new();
    base.load_from_string(STYLE_CSS);
    gtk::style_context_add_provider_for_display(
        &display,
        &base,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    if cfg.theme_sync.from == "waybar"
        && let Some(wb) = waybar::load_theme()
    {
        let css = waybar_overrides(&wb, cfg);
        if !css.is_empty() {
            let p = gtk::CssProvider::new();
            p.load_from_string(&css);
            gtk::style_context_add_provider_for_display(
                &display,
                &p,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
            );
        }
    }

    let user_style = paths::style_file();
    if let Ok(raw) = std::fs::read_to_string(&user_style) {
        let p = gtk::CssProvider::new();
        p.load_from_string(&raw);
        gtk::style_context_add_provider_for_display(
            &display,
            &p,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
    }
}
