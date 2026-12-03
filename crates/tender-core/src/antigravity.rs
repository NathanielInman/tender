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

impl AntigravityStatus {
    pub fn is_low(&self, threshold_pct: u8) -> bool {
        self.on_cooldown
            || u64::from(self.remaining) * 100
                < u64::from(self.estimated_cap) * u64::from(threshold_pct)
    }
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
        // Windows are chained from the first image seen, so look back over several of them.
        let lookback = Duration::hours((window_hours.saturating_mul(4)).max(48) as i64);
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

/// How many `generate_image` calls a line makes, and whether it makes any other call.
fn image_calls(line: &str, val: &Value) -> (usize, bool) {
    if val.get("type").and_then(|v| v.as_str()) != Some("PLANNER_RESPONSE") {
        return (0, false);
    }
    if let Some(arr) = val.get("tool_calls").and_then(|v| v.as_array()) {
        let n = arr
            .iter()
            .filter(|tc| tc.get("name").and_then(|n| n.as_str()) == Some("generate_image"))
            .count();
        return (n, n < arr.len());
    }
    (usize::from(line.contains("\"generate_image\"")), false)
}

fn quota_event(at: DateTime<Utc>, line: &str, val: &Value) -> Option<ImageEvent> {
    let blob = val
        .get("error")
        .and_then(|v| v.as_str())
        .or_else(|| val.get("content").and_then(|v| v.as_str()))
        .unwrap_or(line);
    if !blob.contains("QUOTA_EXHAUSTED") {
        return None;
    }
    let reset_at = extract_embedded_json_string(blob, "quotaResetTimeStamp")
        .as_deref()
        .and_then(parse_rfc3339_utc)?;
    Some(ImageEvent::QuotaExhausted {
        at,
        reset_at,
        model: extract_embedded_json_string(blob, "model")
            .unwrap_or_else(|| "gemini-3.1-flash-image".to_string()),
    })
}

/// A planner line makes one or more calls; their results follow it, one `GENERIC` line each,
/// up to the next planner line. Only a result that is `DONE` used quota.
pub fn parse_transcript_str(raw: &str) -> Vec<ImageEvent> {
    let mut events = Vec::new();
    // (when the calls were made, results still expected, other tools called alongside)
    let mut open: Option<(DateTime<Utc>, usize, bool)> = None;
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if val.get("type").and_then(|v| v.as_str()) == Some("PLANNER_RESPONSE") {
            let (calls, mixed) = image_calls(line, &val);
            open = val
                .get("created_at")
                .and_then(|v| v.as_str())
                .and_then(parse_rfc3339_utc)
                .filter(|_| calls > 0)
                .map(|at| (at, calls, mixed));
            continue;
        }
        let Some((at, left, mixed)) = &mut open else {
            continue;
        };
        if *left == 0 {
            continue;
        }
        match val.get("status").and_then(|v| v.as_str()) {
            Some("ERROR") => {
                *left -= 1;
                events.extend(quota_event(*at, line, &val));
            }
            Some("DONE") => {
                let image = !*mixed
                    || val
                        .get("content")
                        .and_then(|v| v.as_str())
                        .is_some_and(|c| c.contains("Generated image"));
                if image {
                    *left -= 1;
                    events.push(ImageEvent::Generated { at: *at });
                }
            }
            Some("INVALID") => *left -= 1,
            _ => {}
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

    // A reset the API announced ends the window it falls in, whatever the chain of guesses says.
    let mut resets: Vec<DateTime<Utc>> = events
        .iter()
        .filter_map(|e| match e {
            ImageEvent::QuotaExhausted { reset_at, .. } => Some(*reset_at),
            _ => None,
        })
        .collect();
    resets.sort();

    let mut active_win: Option<(DateTime<Utc>, DateTime<Utc>, u32)> = None;
    for ts in generated_ts {
        match &mut active_win {
            Some((_, w_end, count)) if ts < *w_end => {
                *count += 1;
            }
            _ => {
                let chained = ts + window;
                let end = resets
                    .iter()
                    .find(|r| **r > ts)
                    .map_or(chained, |r| chained.min(*r));
                active_win = Some((ts, end, 1));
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

    #[test]
    fn every_parallel_call_counts_and_rejected_ones_do_not() {
        let call = |n: usize| {
            let calls = vec![r#"{"name":"generate_image","args":{}}"#; n].join(",");
            format!(
                r#"{{"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-30T02:55:51Z","tool_calls":[{calls}]}}"#
            )
        };
        let result = |status: &str| {
            format!(
                r#"{{"type":"GENERIC","status":"{status}","content":"Generated image is saved at x"}}"#
            )
        };
        let count = |lines: &[String]| parse_transcript_str(&lines.join("\n")).len();

        assert_eq!(
            count(&[call(3), result("DONE"), result("DONE"), result("DONE")]),
            3
        );
        assert_eq!(count(&[call(1), result("INVALID")]), 0);
        assert_eq!(count(&[call(1)]), 0, "still running");
        // Later results belong to other calls.
        assert_eq!(count(&[call(1), result("DONE"), result("DONE")]), 1);
        assert_eq!(count(&[call(0), result("DONE")]), 0);
        // With another tool called alongside, only image results count.
        let mixed = r#"{"type":"PLANNER_RESPONSE","created_at":"2026-11-30T02:55:51Z","tool_calls":[{"name":"view"},{"name":"generate_image"}]}"#.to_string();
        let other = r#"{"type":"GENERIC","status":"DONE","content":"file text"}"#.to_string();
        assert_eq!(count(&[mixed, other, result("DONE")]), 1);
    }

    #[test]
    fn an_announced_reset_ends_the_window() {
        let t0 = parse_rfc3339_utc("2026-11-29T14:00:00Z").unwrap();
        let reset = t0 + Duration::hours(4);
        // The true window began an hour before the first image this scan can see.
        let mut events: Vec<ImageEvent> = (0..100)
            .map(|i| ImageEvent::Generated {
                at: t0 + Duration::minutes(i),
            })
            .collect();
        events.push(ImageEvent::QuotaExhausted {
            at: t0 + Duration::hours(2),
            reset_at: reset,
            model: "m".into(),
        });
        for i in 1..8 {
            events.push(ImageEvent::Generated {
                at: reset + Duration::minutes(i),
            });
        }
        let st = evaluate_window(&events, reset + Duration::minutes(20), 5, 107, 1);
        assert_eq!((st.used, st.remaining), (7, 100));
    }

    #[test]
    fn scanning_rereads_changed_transcripts_and_skips_old_ones() {
        let dir = crate::testing::TempDir::new("scan");
        let write = |session: &str, n: usize| {
            let logs = dir.path().join(session).join(".system_generated/logs");
            std::fs::create_dir_all(&logs).unwrap();
            let now = Utc::now().to_rfc3339();
            let one = format!(
                "{{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"{now}\",\"tool_calls\":[{{\"name\":\"generate_image\"}}]}}\n{{\"type\":\"GENERIC\",\"status\":\"DONE\"}}\n"
            );
            let p = logs.join("transcript.jsonl");
            std::fs::write(&p, one.repeat(n)).unwrap();
            p
        };
        let mut scanner = TranscriptScanner::default();
        let mut used = || {
            scanner
                .scan(&[dir.path().to_path_buf()], Utc::now(), 5, 107)
                .used
        };
        write("a", 2);
        assert_eq!(used(), 2);
        assert_eq!(used(), 2);
        write("a", 5);
        assert_eq!(used(), 5);
        let old = write("b", 9);
        File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(SystemTime::now() - std::time::Duration::from_secs(90 * 3600))
            .unwrap();
        assert_eq!(used(), 5);
    }
}
