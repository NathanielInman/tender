//! Forgiving reader for Waybar's `config.jsonc`, so `tender-board` opens where the tender
//! module sits on a compositor that cannot say where the click was.

use std::path::PathBuf;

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

pub fn config_path() -> Option<PathBuf> {
    let dir = crate::paths::waybar_dir();
    ["config.jsonc", "config"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.exists())
}

pub fn load_layout() -> Option<BarLayout> {
    std::fs::read_to_string(config_path()?)
        .ok()
        .map(|t| parse_config(&t))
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
    fn finds_the_bar_edge_and_where_tender_sits() {
        let cfg = r#"{ "position": "bottom", "height": 34, // comment
            "modules-right": ["clock", "group/any-name"],
            "group/any-name": { "modules": ["custom/x", "custom/tender"] } }"#;
        let layout = parse_config(cfg);
        assert_eq!(layout.position.as_deref(), Some("bottom"));
        assert_eq!(layout.height, Some(34));
        assert_eq!(layout.along, Some(0.86));
    }
}
