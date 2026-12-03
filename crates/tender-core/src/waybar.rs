//! Forgiving reader for `~/.config/waybar/style.css` and `config.jsonc`
//! so `tender-board` inherits Waybar colors, font, and anchor hints.

use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BarTheme {
    pub font: Option<String>,
    pub background: Option<String>,
    pub foreground: Option<String>,
    pub hover: Option<String>,
    pub colors: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BarLayout {
    pub position: Option<String>,
    pub height: Option<u32>,
    pub along: Option<f64>,
}

impl BarLayout {
    pub fn hint(&self) -> bar_anchor::BarHint {
        let edge = match self.position.as_deref() {
            Some("bottom") => bar_anchor::Edge::Bottom,
            Some("left") => bar_anchor::Edge::Left,
            Some("right") => bar_anchor::Edge::Right,
            _ => bar_anchor::Edge::Top,
        };
        bar_anchor::BarHint {
            edge: Some(edge),
            size: self.height.map(f64::from),
            along: self.along,
        }
    }
}

pub fn style_path() -> PathBuf {
    crate::paths::waybar_dir().join("style.css")
}

pub fn config_path() -> Option<PathBuf> {
    let dir = crate::paths::waybar_dir();
    ["config.jsonc", "config"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.exists())
}

pub fn load_theme() -> Option<BarTheme> {
    std::fs::read_to_string(style_path())
        .ok()
        .map(|t| parse_style(&t))
}

pub fn load_layout() -> Option<BarLayout> {
    std::fs::read_to_string(config_path()?)
        .ok()
        .map(|t| parse_config(&t))
}

fn strip_css_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        match rest[i + 2..].find("*/") {
            Some(j) => rest = &rest[i + 2 + j + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// The literal `value` stands for, or `None` if that cannot be told from this file.
fn literal_color(value: &str, colors: &BTreeMap<String, String>) -> Option<String> {
    let v = value.trim();
    if let Some(name) = v.strip_prefix('@') {
        return colors.get(name).cloned();
    }
    let lower = v.to_ascii_lowercase();
    let hex = v.strip_prefix('#').is_some_and(|h| {
        matches!(h.len(), 3 | 4 | 6 | 8) && h.chars().all(|c| c.is_ascii_hexdigit())
    });
    let func = ["rgb(", "rgba(", "hsl(", "hsla("]
        .iter()
        .any(|f| lower.starts_with(f))
        && v.ends_with(')')
        && !v.contains('@');
    let named = !v.is_empty() && v.chars().all(|c| c.is_ascii_alphabetic());
    (hex || func || named).then(|| v.to_string())
}

fn first_color(value: &str, colors: &BTreeMap<String, String>) -> Option<String> {
    for word in value.split_whitespace() {
        let w = word.trim_end_matches([';', ',']);
        if w.starts_with('#') && w.len() >= 4 && w[1..].chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(w.to_string());
        }
        if let Some(name) = w.strip_prefix('@')
            && let Some(c) = colors.get(name)
        {
            return Some(c.clone());
        }
    }
    let lower = value.to_ascii_lowercase();
    for f in ["rgba(", "rgb("] {
        if let Some(i) = lower.find(f)
            && let Some(j) = value[i..].find(')')
            && !value[i..i + j].contains('@')
        {
            return Some(value[i..i + j + 1].to_string());
        }
    }
    None
}

fn decl<'a>(block: &'a str, prop: &str) -> Option<&'a str> {
    for part in block.split(';') {
        if let Some((k, v)) = part.split_once(':')
            && k.trim().eq_ignore_ascii_case(prop)
        {
            return Some(v.trim());
        }
    }
    None
}

pub fn parse_style(css: &str) -> BarTheme {
    let clean = strip_css_comments(css);
    let mut theme = BarTheme::default();
    let mut blocks_src = String::with_capacity(clean.len());
    for line in clean.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("@define-color ")
            && let Some((name, val)) = rest.split_once(char::is_whitespace)
        {
            // Only a literal is any use elsewhere: the name behind an `@reference` may be
            // defined in a file that is not read here.
            if let Some(v) = literal_color(val.trim().trim_end_matches(';'), &theme.colors) {
                theme.colors.insert(name.trim().to_string(), v);
            }
        } else {
            blocks_src.push_str(line);
            blocks_src.push('\n');
        }
    }
    let mut rest = blocks_src.as_str();
    while let Some(open) = rest.find('{') {
        let sel = rest[..open].trim();
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { break };
        let body = &after[..close];
        rest = &after[close + 1..];

        if sel == "*"
            && theme.font.is_none()
            && let Some(f) = decl(body, "font-family")
        {
            let first = f
                .split(',')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches(['"', '\'']);
            if !first.is_empty() && first != "monospace" {
                theme.font = Some(first.to_string());
            }
        }
        if sel.contains("window#waybar") && !sel.contains('.') {
            if let Some(bg) = decl(body, "background").or_else(|| decl(body, "background-color")) {
                theme.background = first_color(bg, &theme.colors).or(theme.background);
            }
            if let Some(fg) = decl(body, "color") {
                theme.foreground = first_color(fg, &theme.colors).or(theme.foreground);
            }
        }
        if sel.contains(":hover")
            && theme.hover.is_none()
            && let Some(bg) = decl(body, "background").or_else(|| decl(body, "background-color"))
        {
            theme.hover = first_color(bg, &theme.colors);
        }
    }
    theme
}

pub fn parse_config(raw: &str) -> BarLayout {
    let mut no_comments = String::with_capacity(raw.len());
    for line in raw.lines() {
        let mut in_str = false;
        let mut esc = false;
        let mut prev_slash = false;
        let mut cut = line.len();
        for (i, ch) in line.char_indices() {
            if esc {
                esc = false;
                continue;
            }
            if ch == '\\' && in_str {
                esc = true;
                continue;
            }
            if ch == '"' {
                in_str = !in_str;
            } else if !in_str && ch == '/' {
                if prev_slash {
                    cut = i - 1;
                    break;
                }
                prev_slash = true;
                continue;
            }
            prev_slash = false;
        }
        no_comments.push_str(&line[..cut]);
        no_comments.push('\n');
    }

    let Ok(val) = serde_json::from_str::<serde_json::Value>(&no_comments) else {
        return BarLayout::default();
    };
    let obj = val.as_array().and_then(|a| a.first()).unwrap_or(&val);
    let position = obj
        .get("position")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let height = obj
        .get("height")
        .and_then(|v| v.as_u64())
        .and_then(|h| u32::try_from(h).ok());
    let holds_tender = |v: &serde_json::Value| {
        v.as_array()
            .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("custom/tender")))
    };
    // The module itself, or any group holding it.
    let mut names = vec!["custom/tender".to_string()];
    if let Some(map) = obj.as_object() {
        for (k, v) in map {
            if k.starts_with("group/") && v.get("modules").is_some_and(holds_tender) {
                names.push(k.clone());
            }
        }
    }
    let contains_tender = |key: &str| {
        obj.get(key).and_then(|v| v.as_array()).is_some_and(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .any(|x| names.iter().any(|n| n == x))
        })
    };
    let along = if contains_tender("modules-left") {
        Some(0.05)
    } else if contains_tender("modules-center") {
        Some(0.5)
    } else if contains_tender("modules-right") {
        Some(0.86)
    } else {
        None
    };
    BarLayout {
        position,
        height,
        along,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_platform_waybar_style_and_config() {
        let css = r#"
            @define-color bar #282A2E;
            @define-color frost #88C0D0;
            * { font-family: "PragmataPro Liga", monospace; }
            window#waybar { background: rgba(40, 42, 46, 0); color: @fg; }
        "#;
        let theme = parse_style(css);
        assert_eq!(theme.font.as_deref(), Some("PragmataPro Liga"));
        assert_eq!(
            theme.colors.get("frost").map(String::as_str),
            Some("#88C0D0")
        );

        let cfg = r#"{ "position": "bottom", "height": 34, // comment
            "modules-right": ["clock", "group/any-name"],
            "group/any-name": { "modules": ["custom/x", "custom/tender"] } }"#;
        let layout = parse_config(cfg);
        assert_eq!(layout.position.as_deref(), Some("bottom"));
        assert_eq!(layout.height, Some(34));
        assert_eq!(layout.along, Some(0.86));
    }

    #[test]
    fn only_colors_known_to_be_literal_are_kept() {
        let theme = parse_style(
            "@define-color blue #81A1C1;\n@define-color frost @blue;\n@define-color ok @elsewhere;\n@define-color bad shade(@red, 0.5);\n@define-color held yellow;\nwindow#waybar { background: @nowhere; color: rgb(1, 2, 3); }",
        );
        let get = |n: &str| theme.colors.get(n).map(String::as_str);
        assert_eq!(get("frost"), Some("#81A1C1"));
        assert_eq!(get("held"), Some("yellow"));
        assert_eq!(get("ok"), None);
        assert_eq!(get("bad"), None);
        assert_eq!(theme.background, None);
        assert_eq!(theme.foreground.as_deref(), Some("rgb(1, 2, 3)"));
    }
}
