//! Local Antigravity transcript scanner for the hidden 5-hour Nano Banana image bucket.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageEvent {
    Generated {
        at: DateTime<Utc>,
    },
    QuotaExhausted {
        at: DateTime<Utc>,
        reset_at: DateTime<Utc>,
        model: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityStatus {
    pub used: u32,
    pub estimated_cap: u32,
    pub remaining: u32,
    pub window_start: Option<DateTime<Utc>>,
    pub reset_at: Option<DateTime<Utc>>,
    pub on_cooldown: bool,
    pub cooldown_model: Option<String>,
    pub last_429_at: Option<DateTime<Utc>>,
    pub scanned_files: usize,
}

#[derive(Debug, Default)]
pub struct TranscriptScanner {
    cache: HashMap<PathBuf, (SystemTime, u64, Vec<ImageEvent>)>,
}

impl TranscriptScanner {
    pub fn scan(
        &mut self,
        brain_dirs: &[PathBuf],
        now: DateTime<Utc>,
        window_hours: u64,
        estimated_cap: u32,
    ) -> AntigravityStatus {
        let lookback = Duration::hours((window_hours.saturating_mul(2)).max(6) as i64);
        let cutoff = now - lookback;
        let mut all_events = Vec::new();
        let mut scanned_files = 0usize;
        let mut seen_paths = Vec::new();

        for brain in brain_dirs {
            let Ok(entries) = std::fs::read_dir(brain) else {
                continue;
            };
            for entry in entries.flatten() {
                let transcript = entry.path().join(".system_generated/logs/transcript.jsonl");
                let Ok(meta) = std::fs::metadata(&transcript) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let Ok(mtime) = meta.modified() else {
                    continue;
                };
                let mtime_utc: DateTime<Utc> = mtime.into();
                if mtime_utc < cutoff {
                    continue;
                }
                let len = meta.len();
                scanned_files += 1;
                seen_paths.push(transcript.clone());

                let cached_hit = self
                    .cache
                    .get(&transcript)
                    .is_some_and(|(cm, cl, _)| *cm == mtime && *cl == len);
                if !cached_hit {
                    let parsed = parse_transcript(&transcript);
                    self.cache.insert(transcript.clone(), (mtime, len, parsed));
                }
                if let Some((_, _, evs)) = self.cache.get(&transcript) {
                    all_events.extend(evs.iter().cloned());
                }
            }
        }

        self.cache.retain(|k, _| seen_paths.contains(k));
        evaluate_window(&all_events, now, window_hours, estimated_cap, scanned_files)
    }
}

fn parse_rfc3339_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Extract a quoted string field value from a potentially escaped JSON snippet inside an error string.
fn extract_embedded_json_string(haystack: &str, key: &str) -> Option<String> {
    for needle in [format!("\"{key}\""), format!("\\\"{key}\\\"")] {
        let mut search_from = 0;
        while let Some(pos) = haystack[search_from..].find(&needle) {
            let after_key = &haystack[search_from + pos + needle.len()..];
            if let Some(colon) = after_key.find(':') {
                let rest = after_key[colon + 1..].trim_start();
                let unescaped = rest.strip_prefix("\\\"").or_else(|| rest.strip_prefix('"'));
                if let Some(body) = unescaped {
                    let end = body.find("\\\"").or_else(|| body.find('"'));
                    if let Some(e) = end {
                        let candidate = &body[..e];
                        if !candidate.is_empty() {
                            return Some(candidate.to_string());
                        }
                    }
                }
            }
            search_from += pos + needle.len();
        }
    }
    None
}

fn line_has_generate_image_call(line: &str, val: &Value) -> bool {
    if val.get("type").and_then(|v| v.as_str()) != Some("PLANNER_RESPONSE") {
        return false;
    }
    if let Some(arr) = val.get("tool_calls").and_then(|v| v.as_array()) {
        return arr
            .iter()
            .any(|tc| tc.get("name").and_then(|n| n.as_str()) == Some("generate_image"));
    }
    line.contains("\"generate_image\"")
}

pub fn parse_transcript_str(raw: &str) -> Vec<ImageEvent> {
    let lines: Vec<(&str, Option<Value>)> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| (l, serde_json::from_str::<Value>(l).ok()))
        .collect();

    let mut events = Vec::new();
    for (i, (line_str, maybe_val)) in lines.iter().enumerate() {
        let Some(val) = maybe_val.as_ref() else {
            continue;
        };
        if !line_has_generate_image_call(line_str, val) {
            continue;
        }
        let Some(at) = val
            .get("created_at")
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339_utc)
        else {
            continue;
        };
        let Some((next_str, maybe_next)) = lines.get(i + 1) else {
            continue;
        };
        let Some(next_val) = maybe_next.as_ref() else {
            continue;
        };
        let status = next_val
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if status == "ERROR" {
            let err_blob = next_val
                .get("error")
                .and_then(|v| v.as_str())
                .or_else(|| next_val.get("content").and_then(|v| v.as_str()))
                .unwrap_or(next_str);
            if err_blob.contains("QUOTA_EXHAUSTED")
                && let Some(ts_str) = extract_embedded_json_string(err_blob, "quotaResetTimeStamp")
                && let Some(reset_at) = parse_rfc3339_utc(&ts_str)
            {
                let model = extract_embedded_json_string(err_blob, "model")
                    .unwrap_or_else(|| "gemini-3.1-flash-image".to_string());
                events.push(ImageEvent::QuotaExhausted {
                    at,
                    reset_at,
                    model,
                });
            }
        } else {
            events.push(ImageEvent::Generated { at });
        }
    }
    events
}

fn parse_transcript(path: &Path) -> Vec<ImageEvent> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut reader = BufReader::new(file);
    let mut content = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if line.contains("\"generate_image\"")
                    || line.contains("QUOTA_EXHAUSTED")
                    || line.contains("\"PLANNER_RESPONSE\"")
                    || line.contains("\"GENERIC\"")
                {
                    content.push_str(&line);
                }
            }
            Err(_) => break,
        }
    }
    parse_transcript_str(&content)
}

pub fn evaluate_window(
    events: &[ImageEvent],
    now: DateTime<Utc>,
    window_hours: u64,
    default_cap: u32,
    scanned_files: usize,
) -> AntigravityStatus {
    let window = Duration::hours(window_hours as i64);

    let active_429 = events
        .iter()
        .filter_map(|e| match e {
            ImageEvent::QuotaExhausted {
                at,
                reset_at,
                model,
            } if *reset_at > now => Some((*at, *reset_at, model.clone())),
            _ => None,
        })
        .max_by_key(|(_, reset_at, _)| *reset_at);

    let mut generated_ts: Vec<DateTime<Utc>> = events
        .iter()
        .filter_map(|e| match e {
            ImageEvent::Generated { at } => Some(*at),
            _ => None,
        })
        .collect();
    generated_ts.sort();

    if let Some((last_429_at, reset_at, cooldown_model)) = active_429 {
        let window_start = reset_at - window;
        let count_from = window_start - Duration::minutes(2);
        let used = generated_ts
            .iter()
            .filter(|ts| **ts >= count_from && **ts <= reset_at)
            .count() as u32;
        let cap = default_cap.max(used);
        return AntigravityStatus {
            used,
            estimated_cap: cap,
            remaining: 0,
            window_start: Some(window_start),
            reset_at: Some(reset_at),
            on_cooldown: true,
            cooldown_model: Some(cooldown_model),
            last_429_at: Some(last_429_at),
            scanned_files,
        };
    }

    let mut active_win: Option<(DateTime<Utc>, DateTime<Utc>, u32)> = None;
    for ts in generated_ts {
        match &mut active_win {
            Some((_, w_end, count)) if ts < *w_end => {
                *count += 1;
            }
            _ => {
                active_win = Some((ts, ts + window, 1));
            }
        }
    }

    if let Some((w_start, w_end, used)) = active_win
        && now >= w_start
        && now < w_end
    {
        let cap = default_cap.max(used);
        return AntigravityStatus {
            used,
            estimated_cap: cap,
            remaining: cap.saturating_sub(used),
            window_start: Some(w_start),
            reset_at: Some(w_end),
            on_cooldown: false,
            cooldown_model: None,
            last_429_at: None,
            scanned_files,
        };
    }

    AntigravityStatus {
        used: 0,
        estimated_cap: default_cap,
        remaining: default_cap,
        window_start: None,
        reset_at: None,
        on_cooldown: false,
        cooldown_model: None,
        last_429_at: None,
        scanned_files,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_429_and_success_transcripts() {
        let sample = r#"{"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-11-29T14:16:30Z"}
{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T14:16:38Z","tool_calls":[{"name":"generate_image","args":{}}]}
{"step_index":2,"type":"GENERIC","status":"DONE","created_at":"2026-11-29T14:16:45Z","content":"ok"}
{"step_index":3,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-29T16:06:13Z","tool_calls":[{"name":"generate_image","args":{}}]}
{"step_index":4,"type":"GENERIC","status":"ERROR","created_at":"2026-11-29T16:06:21Z","error":"429 Too Many Requests, body: {\"error\":{\"details\":[{\"metadata\":{\"model\":\"gemini-3.1-flash-image\",\"quotaResetTimeStamp\":\"2026-11-29T19:16:42Z\"}}],\"reason\":\"QUOTA_EXHAUSTED\"}}"}
"#;
        let events = parse_transcript_str(sample);
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], ImageEvent::Generated { .. }));
        match &events[1] {
            ImageEvent::QuotaExhausted {
                reset_at, model, ..
            } => {
                assert_eq!(reset_at.to_rfc3339(), "2026-11-29T19:16:42+00:00");
                assert_eq!(model, "gemini-3.1-flash-image");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let during_cd = parse_rfc3339_utc("2026-11-29T17:00:00Z").unwrap();
        let st = evaluate_window(&events, during_cd, 5, 107, 1);
        assert!(st.on_cooldown);
        assert_eq!(st.used, 1);
        assert_eq!(st.remaining, 0);
        assert_eq!(
            st.reset_at.unwrap().to_rfc3339(),
            "2026-11-29T19:16:42+00:00"
        );

        let after_cd = parse_rfc3339_utc("2026-11-29T19:17:00Z").unwrap();
        let st2 = evaluate_window(&events, after_cd, 5, 107, 1);
        assert!(!st2.on_cooldown);
        assert_eq!(st2.used, 0);
        assert_eq!(st2.remaining, 107);
        assert!(st2.reset_at.is_none());
    }

    #[test]
    fn active_5h_window_tracks_remaining_until_rollover() {
        let t0 = parse_rfc3339_utc("2026-11-29T14:00:00Z").unwrap();
        let events = vec![
            ImageEvent::Generated { at: t0 },
            ImageEvent::Generated {
                at: t0 + Duration::minutes(20),
            },
            ImageEvent::Generated {
                at: t0 + Duration::minutes(40),
            },
        ];
        let st = evaluate_window(&events, t0 + Duration::hours(2), 5, 107, 1);
        assert!(!st.on_cooldown);
        assert_eq!(st.used, 3);
        assert_eq!(st.remaining, 104);
        assert_eq!(st.reset_at, Some(t0 + Duration::hours(5)));

        let rolled = evaluate_window(&events, t0 + Duration::hours(5), 5, 107, 1);
        assert_eq!(rolled.used, 0);
        assert_eq!(rolled.remaining, 107);
        assert!(rolled.reset_at.is_none());
    }
}
