//! Monthly credit subscriptions (ElevenLabs, Suno, Meshy and the like): balance readings, the
//! refills seen between them, and when each one comes back.
//!
//! Three sources, never mixed up: a configured reset day (`[credits.<key>]` in config.toml), a
//! reset time the service's API reports, and refills tender saw happen (the balance rose between
//! two readings). The API wins over the config; a refill seen ahead of the configured day closes
//! that cycle early without touching the config, and two refills on another day suggest a change.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Datelike, Duration, Local, LocalResult, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use crate::config::{Config, CostConfig, CreditConfig};
use crate::store::{FileLock, write_atomic};

const MAX_READINGS: usize = 400;
const MAX_REFILLS: usize = 24;
/// A reading older than this is shown as stale.
pub const STALE_HOURS: i64 = 24;
/// How far back the spending pace looks.
const PACE_DAYS: i64 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// tender read the service's API.
    Live,
    /// Someone told tender (`tender credits set`), usually an agent that just asked the service.
    Reported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    pub at: DateTime<Utc>,
    pub source: Source,
    pub left: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dl_left: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dl_limit: Option<u64>,
    /// When the service itself says the credits come back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_reset: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

/// Credits came back somewhere between `after` (the reading before) and `seen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refill {
    pub after: DateTime<Utc>,
    pub seen: DateTime<Utc>,
}

impl Refill {
    /// The day of the month it happened, when both readings fall on the same date.
    pub fn day(&self, utc: bool) -> Option<NaiveDate> {
        let (a, b) = (date_in(self.after, utc), date_in(self.seen, utc));
        (a == b).then_some(b)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceState {
    #[serde(default)]
    pub readings: Vec<Reading>,
    #[serde(default)]
    pub refills: Vec<Refill>,
}

/// `credits.json`: every reading and refill, per service key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditsState {
    #[serde(default)]
    pub services: BTreeMap<String, ServiceState>,
}

impl CreditsState {
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).with_context(|| {
                format!(
                    "{} is unreadable (fix it, or move it away to start over)",
                    path.display()
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Change the file against its latest version on disk.
    pub fn update<R>(path: &Path, change: impl FnOnce(&mut Self) -> R) -> Result<(Self, R)> {
        let _lock = FileLock::exclusive(&path.with_extension("lock"))?;
        let mut state = Self::load(path)?;
        let out = change(&mut state);
        let raw = serde_json::to_string_pretty(&state)?;
        write_atomic(path, format!("{raw}\n").as_bytes())?;
        Ok((state, out))
    }

    /// Add a reading. Returns the refill it shows, if the credits came back since the last one.
    pub fn record(&mut self, key: &str, reading: Reading) -> Option<Refill> {
        let svc = self.services.entry(key.to_string()).or_default();
        let refill = svc
            .readings
            .iter()
            .rev()
            .find(|p| p.at <= reading.at)
            .filter(|p| refilled_between(p, &reading))
            .map(|p| Refill {
                after: p.at,
                seen: reading.at,
            });
        if let Some(f) = refill {
            svc.refills.push(f);
            svc.refills.sort_by_key(|f| f.seen);
            let drop = svc.refills.len().saturating_sub(MAX_REFILLS);
            svc.refills.drain(..drop);
        }
        svc.readings.push(reading);
        svc.readings.sort_by_key(|r| r.at);
        let drop = svc.readings.len().saturating_sub(MAX_READINGS);
        svc.readings.drain(..drop);
        refill
    }
}

fn refilled_between(p: &Reading, r: &Reading) -> bool {
    let limit = r.limit.or(p.limit).unwrap_or(0);
    let rose = r.left > p.left && r.left - p.left >= (limit / 50).max(1);
    let dl_rose = matches!((p.dl_left, r.dl_left), (Some(a), Some(b)) if b > a);
    let moved =
        matches!((p.next_reset, r.next_reset), (Some(a), Some(b)) if b > a + Duration::days(1));
    rose || dl_rose || moved
}

/// One line of `credits-ledger.jsonl`: credits an agent or person spent and said so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spend {
    pub ts: DateTime<Utc>,
    pub service: String,
    pub credits: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub downloads: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

pub fn append_spend(path: &Path, spend: &Spend) -> Result<()> {
    let _lock = FileLock::exclusive(&path.with_extension("lock"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    writeln!(f, "{}", serde_json::to_string(spend)?)?;
    f.sync_all()?;
    Ok(())
}

/// Spends in time order, and how many lines could not be read.
pub fn load_spends(path: &Path) -> Result<(Vec<Spend>, usize)> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut bad = 0;
    let mut out: Vec<Spend> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).map_err(|_| bad += 1).ok())
        .collect();
    out.sort_by_key(|s| s.ts);
    Ok((out, bad))
}

// ---- Calendar ------------------------------------------------------------------------------

fn date_in(t: DateTime<Utc>, utc: bool) -> NaiveDate {
    if utc {
        t.date_naive()
    } else {
        t.with_timezone(&Local).date_naive()
    }
}

fn days_in_month(y: i32, m: u32) -> u32 {
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(28)
}

fn add_months(y: i32, m: u32, delta: i32) -> (i32, u32) {
    let idx = y * 12 + m as i32 - 1 + delta;
    (idx.div_euclid(12), idx.rem_euclid(12) as u32 + 1)
}

/// The reset on `day` (clamped to the month's end) of year `y`, month `m`.
fn occurrence(c: &CreditConfig, day: u32, y: i32, m: u32) -> Option<DateTime<Utc>> {
    let (h, mi) = c.reset_hm();
    let naive =
        NaiveDate::from_ymd_opt(y, m, day.min(days_in_month(y, m)))?.and_hms_opt(h, mi, 0)?;
    if c.is_utc() {
        return Some(Utc.from_utc_datetime(&naive));
    }
    match Local.from_local_datetime(&naive) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => Some(t.with_timezone(&Utc)),
        // A time skipped by a clock change: the first minute after it.
        LocalResult::None => Local
            .from_local_datetime(&(naive + Duration::hours(1)))
            .earliest()
            .map(|t| t.with_timezone(&Utc)),
    }
}

/// The configured resets just before and after `t`: `prev <= t < next`.
fn around(c: &CreditConfig, day: u32, t: DateTime<Utc>) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let d = date_in(t, c.is_utc());
    let list: Vec<DateTime<Utc>> = (-2..=2)
        .filter_map(|delta| {
            let (y, m) = add_months(d.year(), d.month(), delta);
            occurrence(c, day, y, m)
        })
        .collect();
    list.windows(2)
        .find(|w| w[0] <= t && t < w[1])
        .map(|w| (w[0], w[1]))
}

/// The same instant a month later or earlier (the day clamped to the month's end), in UTC.
fn shift_month(t: DateTime<Utc>, delta: i32) -> DateTime<Utc> {
    let (y, m) = add_months(t.year(), t.month(), delta);
    let day = t.day().min(days_in_month(y, m));
    NaiveDate::from_ymd_opt(y, m, day)
        .map(|d| Utc.from_utc_datetime(&d.and_time(t.time())))
        .unwrap_or(t)
}

fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

// ---- What the drawer, lamp and CLI show ----------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Freshness {
    Live,
    Reported,
    /// The last reading is over a day old.
    Stale,
    /// A reset passed since the last reading, so the allowance is assumed back.
    Assumed,
    /// Never read.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ResetSource {
    /// The service's API said when.
    Api,
    /// `reset_day` in config.toml.
    Config,
    /// No `reset_day`: taken from a refill tender saw.
    Learned,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Empty {
    Credits,
    Downloads,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceView {
    pub key: String,
    pub name: String,
    pub group: String,
    pub reader: String,
    pub plan: Option<String>,
    pub url: Option<String>,
    /// Credits left, less any spends reported since the reading.
    pub left: Option<u64>,
    pub limit: Option<u64>,
    pub dl_left: Option<u64>,
    pub dl_limit: Option<u64>,
    /// Credits reported spent since the reading (already taken off `left`).
    pub spent_since_read: u64,
    pub read_at: Option<DateTime<Utc>>,
    pub freshness: Freshness,
    pub next_reset: Option<DateTime<Utc>>,
    pub reset_source: ResetSource,
    /// The previous reset, the start of this cycle.
    pub cycle_start: Option<DateTime<Utc>>,
    /// This cycle's credits came back before the configured day, so the countdown skipped ahead.
    pub refilled_early: Option<DateTime<Utc>>,
    /// A reading after the configured reset still showed the old balance.
    pub overdue_since: Option<DateTime<Utc>>,
    pub suggestion: Option<String>,
    /// Credits a day over the last week of this cycle.
    pub pace_per_day: Option<f64>,
    /// Credits left at the reset at that pace (negative: runs out first).
    pub projected_at_reset: Option<i64>,
    pub empty: Option<Empty>,
    /// Readings this cycle, for the balance chart.
    pub history: Vec<(DateTime<Utc>, u64)>,
    pub costs: Vec<CostConfig>,
}

impl ServiceView {
    pub fn secs_to_reset(&self, now: DateTime<Utc>) -> Option<i64> {
        self.next_reset.map(|t| (t - now).num_seconds().max(0))
    }

    /// Two letters for the bar: the capitals of `ElevenLabs`, else the first two of the name.
    pub fn abbr(&self) -> String {
        let caps: String = self
            .name
            .chars()
            .filter(|c| c.is_ascii_uppercase())
            .collect();
        if caps.len() >= 2 {
            caps.chars().take(2).collect()
        } else {
            self.name.chars().take(2).collect::<String>().to_uppercase()
        }
    }
}

/// `41200` as `41,200`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// A count short enough for the bar, rounded down: `41`, `2.1k`, `121k`, `1.2M`.
pub fn compact(n: u64) -> String {
    let short = |n: u64, unit: u64, suffix: &str| {
        let tenths = n * 10 / unit;
        if tenths < 100 && !tenths.is_multiple_of(10) {
            format!("{}.{}{suffix}", tenths / 10, tenths % 10)
        } else {
            format!("{}{suffix}", n / unit)
        }
    };
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => short(n, 1_000, "k"),
        _ => short(n, 1_000_000, "M"),
    }
}

/// When a reset happens, in local time: `Dec 27 18:49`.
pub fn format_when(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%b %-d %H:%M").to_string()
}

impl ServiceView {
    /// One line for the tooltip and `tender status`.
    pub fn summary(&self, now: DateTime<Utc>) -> String {
        let amount = match (self.left, self.limit) {
            (Some(l), Some(m)) => format!("{} / {}", thousands(l), thousands(m)),
            (Some(l), None) => thousands(l),
            (None, Some(m)) => format!("? / {}", thousands(m)),
            (None, None) => "?".into(),
        };
        let dl = match (self.dl_left, self.dl_limit) {
            (Some(l), Some(m)) => format!(" · dl {l}/{m}"),
            (Some(l), None) => format!(" · dl {l}"),
            _ => String::new(),
        };
        let reset = match (self.next_reset, self.reset_source) {
            (Some(t), ResetSource::Learned) => format!(
                " · refills ~{} ({})",
                format_when(t),
                format_wait((t - now).num_seconds())
            ),
            (Some(t), _) => format!(
                " · refills {} ({})",
                format_when(t),
                format_wait((t - now).num_seconds())
            ),
            (None, _) => " · reset day not set".into(),
        };
        let fresh = match (self.freshness, self.read_at) {
            (Freshness::Assumed, _) => " · assumed refilled".to_string(),
            (Freshness::Stale, Some(at)) => {
                format!(" · read {} ago", format_wait((now - at).num_seconds()))
            }
            (Freshness::Unknown, _) => " · never read".to_string(),
            _ => String::new(),
        };
        format!("{}: {amount}{dl}{reset}{fresh}", self.name)
    }
}

/// A short wait: `20d`, `6d`, `5h`, `40m`.
pub fn format_wait(secs: i64) -> String {
    let s = secs.max(0);
    if s >= 86_400 {
        format!("{}d", s / 86_400)
    } else if s >= 3_600 {
        format!("{}h", s / 3_600)
    } else {
        format!("{}m", (s / 60).max(1))
    }
}

struct Schedule {
    prev: DateTime<Utc>,
    next: DateTime<Utc>,
    source: ResetSource,
    /// The day of the month used, for config schedules.
    day: Option<u32>,
}

fn configured_schedule(
    c: &CreditConfig,
    refills: &[Refill],
    now: DateTime<Utc>,
) -> Option<Schedule> {
    let (day, source) = match c.reset_day {
        Some(d) => (u32::from(d), ResetSource::Config),
        None => {
            let d = refills.iter().rev().find_map(|f| f.day(c.is_utc()))?;
            (d.day(), ResetSource::Learned)
        }
    };
    let (prev, next) = around(c, day, now)?;
    Some(Schedule {
        prev,
        next,
        source,
        day: Some(day),
    })
}

/// Which configured reset a refill answered: the one inside its window, else the nearer one.
fn attributed(c: &CreditConfig, day: u32, f: &Refill) -> Option<DateTime<Utc>> {
    let (p, n) = around(c, day, f.seen)?;
    if f.after <= p {
        return Some(p);
    }
    Some(if n - f.seen < f.seen - p { n } else { p })
}

pub fn view(
    key: &str,
    c: &CreditConfig,
    svc: Option<&ServiceState>,
    spends: &[Spend],
    now: DateTime<Utc>,
) -> ServiceView {
    let empty_state = ServiceState::default();
    let svc = svc.unwrap_or(&empty_state);
    let latest = svc.readings.iter().rev().find(|r| r.at <= now);
    let limit = latest.and_then(|r| r.limit).or(c.allowance);
    let dl_limit = latest.and_then(|r| r.dl_limit).or(c.downloads);
    let mut suggestion = None;
    let mut refilled_early = None;
    let mut overdue_since = None;
    let mut reset_passed = false;

    let api_next = latest.and_then(|r| r.next_reset);
    let sched = if let Some(mut t) = api_next {
        let mut prev = shift_month(t, -1);
        while t <= now {
            reset_passed = true;
            prev = t;
            t = shift_month(t, 1);
        }
        if let Some(day) = c.reset_day {
            let api_day = date_in(t, c.is_utc()).day();
            if api_day != u32::from(day) {
                suggestion = Some(format!(
                    "The API says the {}; set reset_day = {api_day} in [credits.{key}]",
                    ordinal(api_day)
                ));
            }
        }
        Some(Schedule {
            prev,
            next: t,
            source: ResetSource::Api,
            day: None,
        })
    } else {
        configured_schedule(c, &svc.refills, now).map(|mut s| {
            let day = s.day.unwrap_or(1);
            let answered = |o: DateTime<Utc>| {
                svc.refills
                    .iter()
                    .rev()
                    .find(|f| attributed(c, day, f) == Some(o))
                    .copied()
            };
            if let Some(f) = answered(s.next) {
                // The credits for the coming reset are already here: that cycle has started.
                refilled_early = Some(f.seen);
                s.prev = s.next;
                s.next = around(c, day, s.next).map(|(_, n)| n).unwrap_or(s.next);
            } else if answered(s.prev).is_none() {
                match latest {
                    Some(r) if r.at < s.prev => reset_passed = true,
                    Some(r)
                        if r.at > s.prev + Duration::hours(1)
                            && svc.readings.iter().any(|x| x.at < s.prev) =>
                    {
                        overdue_since = Some(s.prev);
                    }
                    _ => {}
                }
            }
            if s.source == ResetSource::Config {
                let days: Vec<u32> = svc
                    .refills
                    .iter()
                    .rev()
                    .take(2)
                    .filter_map(|f| f.day(c.is_utc()).map(|d| d.day()))
                    .collect();
                if days.len() == 2 && days[0] == days[1] && days[0] != day {
                    suggestion = Some(format!(
                        "Refilled on the {} twice; set reset_day = {} in [credits.{key}]",
                        ordinal(days[0]),
                        days[0]
                    ));
                }
            } else {
                suggestion = Some(format!(
                    "Learned the {} from a refill; set reset_day = {day} in [credits.{key}] to keep it",
                    ordinal(day)
                ));
            }
            s
        })
    };

    let freshness = match latest {
        None => Freshness::Unknown,
        Some(_) if reset_passed => Freshness::Assumed,
        Some(r) if now - r.at > Duration::hours(STALE_HOURS) => Freshness::Stale,
        Some(r) if r.source == Source::Live => Freshness::Live,
        Some(_) => Freshness::Reported,
    };

    let base_at = if reset_passed {
        sched.as_ref().map(|s| s.prev)
    } else {
        latest.map(|r| r.at)
    };
    let after_base: Vec<&Spend> = spends
        .iter()
        .filter(|s| s.service == key && base_at.is_some_and(|b| s.ts > b))
        .collect();
    let spent: u64 = after_base.iter().map(|s| s.credits).sum();
    let dl_spent: u64 = after_base.iter().map(|s| s.downloads).sum();

    let (left, dl_left) = if reset_passed {
        (limit, dl_limit)
    } else {
        (latest.map(|r| r.left), latest.and_then(|r| r.dl_left))
    };
    let left = left.map(|l| l.saturating_sub(spent));
    let dl_left = dl_left.map(|l| l.saturating_sub(dl_spent));

    let cycle_start = sched
        .as_ref()
        .map(|s| s.prev)
        .or_else(|| svc.refills.last().map(|f| f.seen));
    let in_cycle: Vec<&Reading> = svc
        .readings
        .iter()
        .filter(|r| r.at <= now && cycle_start.is_none_or(|s| r.at >= s))
        .collect();
    let history = in_cycle.iter().map(|r| (r.at, r.left)).collect();
    let recent: Vec<&&Reading> = in_cycle
        .iter()
        .filter(|r| r.at >= now - Duration::days(PACE_DAYS))
        .collect();
    let pace_per_day = match (recent.first(), recent.last()) {
        (Some(a), Some(b)) if b.at - a.at >= Duration::hours(12) && !reset_passed => {
            let days = (b.at - a.at).num_seconds() as f64 / 86_400.0;
            Some((a.left.saturating_sub(b.left)) as f64 / days)
        }
        _ => None,
    };
    let projected_at_reset = match (pace_per_day, left, sched.as_ref()) {
        (Some(p), Some(l), Some(s)) => {
            let days = (s.next - now).num_seconds().max(0) as f64 / 86_400.0;
            Some(l as i64 - (p * days).round() as i64)
        }
        _ => None,
    };

    let empty = if freshness == Freshness::Unknown {
        None
    } else if c.alert_on.credits() && left.is_some_and(|l| l <= c.empty_below) {
        Some(Empty::Credits)
    } else if c.alert_on.downloads() && dl_left == Some(0) {
        Some(Empty::Downloads)
    } else {
        None
    };

    ServiceView {
        key: key.to_string(),
        name: c.name(key),
        group: c.group(key),
        reader: c.reader(key).to_string(),
        plan: latest
            .and_then(|r| r.plan.clone())
            .or_else(|| c.plan.clone()),
        url: c.url.clone(),
        left,
        limit,
        dl_left,
        dl_limit,
        spent_since_read: spent,
        read_at: latest.map(|r| r.at),
        freshness,
        next_reset: sched.as_ref().map(|s| s.next),
        reset_source: sched
            .as_ref()
            .map(|s| s.source)
            .unwrap_or(ResetSource::Unknown),
        cycle_start,
        refilled_early,
        overdue_since,
        suggestion,
        pace_per_day,
        projected_at_reset,
        empty,
        history,
        costs: c.costs.clone(),
    }
}

/// Every configured service, grouped (audio, 3d, then the rest) and named in order.
pub fn views(
    cfg: &Config,
    state: &CreditsState,
    spends: &[Spend],
    now: DateTime<Utc>,
) -> Vec<ServiceView> {
    let mut out: Vec<ServiceView> = cfg
        .credits
        .iter()
        .map(|(k, c)| view(k, c, state.services.get(k), spends, now))
        .collect();
    let rank = |g: &str| match g {
        "images" => 0,
        "audio" => 1,
        "3d" => 2,
        "video" => 3,
        _ => 4,
    };
    out.sort_by(|a, b| {
        (rank(&a.group), &a.group, &a.name).cmp(&(rank(&b.group), &b.group, &b.name))
    });
    out
}

/// One empty service for the lamp: which meter ran out and how long it waits.
#[derive(Debug, Clone, PartialEq)]
pub struct Outage {
    pub key: String,
    pub abbr: String,
    pub name: String,
    pub empty: Empty,
    pub wait_secs: Option<i64>,
    /// Empty with the refill further off than `credit_long_wait_days` (or unknown).
    pub long: bool,
}

/// Every empty service the lamp watches, the longest wait first.
pub fn outages(views: &[ServiceView], cfg: &Config, now: DateTime<Utc>) -> Vec<Outage> {
    let long_secs = cfg.credit_long_wait_days as i64 * 86_400;
    let mut out: Vec<Outage> = views
        .iter()
        .filter(|v| cfg.watches(&v.key))
        .filter_map(|v| {
            let empty = v.empty?;
            let wait = v.secs_to_reset(now);
            Some(Outage {
                key: v.key.clone(),
                abbr: v.abbr(),
                name: v.name.clone(),
                empty,
                wait_secs: wait,
                long: wait.is_none_or(|w| w > long_secs),
            })
        })
        .collect();
    out.sort_by_key(|o| std::cmp::Reverse((o.long, o.wait_secs.unwrap_or(i64::MAX))));
    out
}

// ---- Reading the APIs ----------------------------------------------------------------------

/// The broker secret a live reader needs.
pub fn key_env(reader: &str) -> Option<&'static str> {
    match reader {
        "elevenlabs" => Some("ELEVENLABS_API_KEY"),
        "meshy" => Some("MESHY_API_KEY"),
        _ => None,
    }
}

fn get_json(url: &str, header: (&str, &str)) -> Result<serde_json::Value> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .build()
        .into();
    let mut resp = agent
        .get(url)
        .header(header.0, header.1)
        .call()
        .map_err(|e| anyhow::anyhow!("GET {url}: {e}"))?;
    let status = resp.status().as_u16();
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| anyhow::anyhow!("GET {url}: reading the answer: {e}"))?;
    if !(200..300).contains(&status) {
        let short: String = body.chars().take(200).collect();
        bail!(
            "GET {url}: HTTP {status}: {}",
            short.replace(header.1, "[key]")
        );
    }
    serde_json::from_str(&body).with_context(|| format!("GET {url}: the answer is not JSON"))
}

pub fn parse_elevenlabs(v: &serde_json::Value, now: DateTime<Utc>) -> Result<Reading> {
    let used = v["character_count"]
        .as_u64()
        .context("ElevenLabs: no character_count")?;
    let limit = v["character_limit"]
        .as_u64()
        .context("ElevenLabs: no character_limit")?;
    let next_reset = v["next_character_count_reset_unix"]
        .as_i64()
        .and_then(|s| Utc.timestamp_opt(s, 0).single());
    Ok(Reading {
        at: now,
        source: Source::Live,
        left: limit.saturating_sub(used),
        limit: Some(limit),
        dl_left: None,
        dl_limit: None,
        next_reset,
        plan: v["tier"].as_str().map(str::to_string),
    })
}

pub fn parse_meshy(v: &serde_json::Value, now: DateTime<Utc>) -> Result<Reading> {
    let left = v["balance"].as_u64().context("Meshy: no balance")?;
    Ok(Reading {
        at: now,
        source: Source::Live,
        left,
        limit: None,
        dl_left: None,
        dl_limit: None,
        next_reset: None,
        plan: None,
    })
}

/// Read one service's balance. Its key must be in the environment (`broker exec` puts it there).
pub fn read_live(reader: &str, now: DateTime<Utc>) -> Result<Reading> {
    let env = key_env(reader).with_context(|| format!("`{reader}` has no API reader"))?;
    let key = std::env::var(env).with_context(|| format!("{env} is not in the environment"))?;
    match reader {
        "elevenlabs" => parse_elevenlabs(
            &get_json(
                "https://api.elevenlabs.io/v1/user/subscription",
                ("xi-api-key", &key),
            )?,
            now,
        ),
        "meshy" => parse_meshy(
            &get_json(
                "https://api.meshy.ai/openapi/v1/balance",
                ("Authorization", &format!("Bearer {key}")),
            )?,
            now,
        ),
        other => bail!("`{other}` has no API reader"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn utc_cfg(day: Option<u8>, time: &str) -> CreditConfig {
        CreditConfig {
            reset_day: day,
            reset_time: time.into(),
            reset_tz: "utc".into(),
            allowance: Some(3000),
            ..Default::default()
        }
    }

    fn reading(at: &str, left: u64) -> Reading {
        Reading {
            at: t(at),
            source: Source::Live,
            left,
            limit: None,
            dl_left: None,
            dl_limit: None,
            next_reset: None,
            plan: None,
        }
    }

    fn state(rs: Vec<Reading>) -> ServiceState {
        let mut s = CreditsState::default();
        for r in rs {
            s.record("meshy", r);
        }
        s.services.remove("meshy").unwrap()
    }

    #[test]
    fn configured_day_gives_the_next_reset_and_clamps_short_months() {
        let c = utc_cfg(Some(12), "00:00");
        let v = view("meshy", &c, None, &[], t("2026-12-07T16:00:00Z"));
        assert_eq!(v.next_reset, Some(t("2026-12-12T00:00:00Z")));
        assert_eq!(v.reset_source, ResetSource::Config);
        assert_eq!(v.freshness, Freshness::Unknown);

        let c = utc_cfg(Some(31), "08:30");
        let v = view("x", &c, None, &[], t("2027-02-10T00:00:00Z"));
        assert_eq!(v.next_reset, Some(t("2027-02-28T08:30:00Z")));
        let v = view("x", &c, None, &[], t("2027-02-28T09:00:00Z"));
        assert_eq!(v.next_reset, Some(t("2027-03-31T08:30:00Z")));
    }

    #[test]
    fn a_rising_balance_is_a_refill_and_spending_is_not() {
        let mut s = CreditsState::default();
        assert!(
            s.record("m", reading("2026-12-01T00:00:00Z", 500))
                .is_none()
        );
        assert!(
            s.record("m", reading("2026-12-02T00:00:00Z", 480))
                .is_none()
        );
        let f = s
            .record("m", reading("2026-12-11T09:00:00Z", 3000))
            .unwrap();
        assert_eq!(f.after, t("2026-12-02T00:00:00Z"));
        assert_eq!(s.services["m"].refills.len(), 1);
    }

    #[test]
    fn an_early_refill_closes_the_cycle_without_touching_the_config() {
        let c = utc_cfg(Some(12), "00:00");
        let svc = state(vec![
            reading("2026-12-10T20:00:00Z", 27),
            reading("2026-12-11T09:00:00Z", 3000),
        ]);
        let v = view("meshy", &c, Some(&svc), &[], t("2026-12-11T10:00:00Z"));
        assert_eq!(v.refilled_early, Some(t("2026-12-11T09:00:00Z")));
        assert_eq!(v.next_reset, Some(t("2027-01-12T00:00:00Z")));
        assert_eq!(v.left, Some(3000));
        assert!(v.empty.is_none());
    }

    #[test]
    fn two_refills_on_another_day_suggest_changing_it() {
        let c = utc_cfg(Some(12), "00:00");
        let svc = state(vec![
            reading("2026-11-11T01:00:00Z", 5),
            reading("2026-11-11T09:00:00Z", 3000),
            reading("2026-12-11T01:00:00Z", 10),
            reading("2026-12-11T09:00:00Z", 3000),
        ]);
        let v = view("meshy", &c, Some(&svc), &[], t("2026-12-11T10:00:00Z"));
        assert!(
            v.suggestion.as_deref().unwrap().contains("reset_day = 11"),
            "{:?}",
            v.suggestion
        );
    }

    #[test]
    fn a_passed_reset_assumes_the_allowance_is_back() {
        let c = utc_cfg(Some(12), "00:00");
        let svc = state(vec![reading("2026-11-17T00:00:00Z", 27)]);
        let v = view("meshy", &c, Some(&svc), &[], t("2026-12-13T00:00:00Z"));
        assert_eq!(v.freshness, Freshness::Assumed);
        assert_eq!(v.left, Some(3000));
        assert_eq!(v.next_reset, Some(t("2027-01-12T00:00:00Z")));

        let before = view("meshy", &c, Some(&svc), &[], t("2026-12-07T00:00:00Z"));
        assert_eq!(before.freshness, Freshness::Stale);
        assert_eq!(before.left, Some(27));
    }

    #[test]
    fn a_reading_after_the_reset_with_no_refill_is_overdue() {
        let c = utc_cfg(Some(12), "00:00");
        let svc = state(vec![
            reading("2026-12-11T00:00:00Z", 40),
            reading("2026-12-12T10:00:00Z", 40),
        ]);
        let v = view("meshy", &c, Some(&svc), &[], t("2026-12-12T11:00:00Z"));
        assert_eq!(v.overdue_since, Some(t("2026-12-12T00:00:00Z")));
        assert_eq!(v.left, Some(40));
    }

    #[test]
    fn without_a_day_one_refill_teaches_it() {
        let c = utc_cfg(None, "00:00");
        let svc = state(vec![
            reading("2026-11-16T01:00:00Z", 3),
            reading("2026-11-16T05:00:00Z", 3000),
        ]);
        let v = view("meshy", &c, Some(&svc), &[], t("2026-12-07T00:00:00Z"));
        assert_eq!(v.reset_source, ResetSource::Learned);
        assert_eq!(v.next_reset, Some(t("2026-12-16T00:00:00Z")));
        assert!(v.suggestion.unwrap().contains("reset_day = 16"));
    }

    #[test]
    fn the_api_reset_wins_and_rolls_forward_once_passed() {
        let c = utc_cfg(Some(28), "00:49");
        let mut r = reading("2026-12-07T16:00:00Z", 41_200);
        r.limit = Some(122_600);
        r.next_reset = Some(t("2026-12-28T00:49:00Z"));
        let svc = state(vec![r]);
        let v = view("elevenlabs", &c, Some(&svc), &[], t("2026-12-07T17:00:00Z"));
        assert_eq!(v.reset_source, ResetSource::Api);
        assert_eq!(v.next_reset, Some(t("2026-12-28T00:49:00Z")));
        assert!(v.suggestion.is_none());
        let later = view("elevenlabs", &c, Some(&svc), &[], t("2026-12-29T00:00:00Z"));
        assert_eq!(later.freshness, Freshness::Assumed);
        assert_eq!(later.left, Some(122_600));
        assert_eq!(later.next_reset, Some(t("2027-01-28T00:49:00Z")));
    }

    #[test]
    fn reported_spends_come_off_the_last_reading() {
        let c = utc_cfg(Some(13), "14:40");
        let mut r = reading("2026-12-07T15:00:00Z", 9040);
        r.source = Source::Reported;
        r.dl_left = Some(3);
        let svc = state(vec![r]);
        let spend = |at: &str, credits, downloads| Spend {
            ts: t(at),
            service: "meshy".into(),
            credits,
            downloads,
            what: None,
            tag: None,
        };
        let spends = vec![
            spend("2026-12-07T14:00:00Z", 999, 0),
            spend("2026-12-07T16:00:00Z", 10, 0),
            spend("2026-12-07T16:30:00Z", 0, 3),
        ];
        let v = view("meshy", &c, Some(&svc), &spends, t("2026-12-07T17:00:00Z"));
        assert_eq!(v.left, Some(9030));
        assert_eq!(v.dl_left, Some(0));
        assert_eq!(v.freshness, Freshness::Reported);
        assert_eq!(v.empty, Some(Empty::Downloads));
    }

    #[test]
    fn alert_on_picks_the_meter_that_counts_as_empty() {
        use crate::config::AlertOn;
        let mut c = utc_cfg(Some(13), "14:40");
        c.empty_below = 9;
        let mut low_credits = reading("2026-12-07T15:00:00Z", 5);
        low_credits.dl_left = Some(40);
        let mut no_downloads = reading("2026-12-07T15:00:00Z", 9040);
        no_downloads.dl_left = Some(0);
        let empty = |c: &CreditConfig, r: &Reading| {
            view(
                "suno",
                c,
                Some(&state(vec![r.clone()])),
                &[],
                t("2026-12-07T16:00:00Z"),
            )
            .empty
        };
        assert_eq!(empty(&c, &low_credits), Some(Empty::Credits));
        assert_eq!(empty(&c, &no_downloads), Some(Empty::Downloads));
        c.alert_on = AlertOn::Downloads;
        assert_eq!(empty(&c, &low_credits), None);
        assert_eq!(empty(&c, &no_downloads), Some(Empty::Downloads));
        c.alert_on = AlertOn::Credits;
        assert_eq!(empty(&c, &low_credits), Some(Empty::Credits));
        assert_eq!(empty(&c, &no_downloads), None);
    }

    #[test]
    fn compact_counts_fit_the_bar() {
        let got: Vec<String> = [0, 41, 999, 1_000, 2_140, 9_999, 10_000, 121_146, 1_250_000]
            .into_iter()
            .map(compact)
            .collect();
        assert_eq!(
            got,
            [
                "0", "41", "999", "1k", "2.1k", "9.9k", "10k", "121k", "1.2M"
            ]
        );
    }

    #[test]
    fn pace_projects_the_balance_at_the_reset() {
        let c = utc_cfg(Some(28), "00:00");
        let svc = state(vec![
            reading("2026-12-01T00:00:00Z", 50_000),
            reading("2026-12-06T00:00:00Z", 40_000),
        ]);
        let v = view("x", &c, Some(&svc), &[], t("2026-12-06T00:00:00Z"));
        assert_eq!(v.pace_per_day, Some(2000.0));
        assert_eq!(v.projected_at_reset, Some(40_000 - 44_000));
    }

    #[test]
    fn outages_list_every_empty_service_longest_wait_first() {
        let mut cfg = Config::default();
        cfg.credits.insert(
            "meshy".into(),
            CreditConfig {
                empty_below: 29,
                ..utc_cfg(Some(12), "00:00")
            },
        );
        let mut suno = utc_cfg(Some(13), "00:00");
        suno.name = Some("Suno".into());
        cfg.credits.insert("suno".into(), suno);
        let mut st = CreditsState::default();
        st.record("meshy", reading("2026-12-07T10:00:00Z", 27));
        let mut s = reading("2026-12-07T10:00:00Z", 9040);
        s.dl_left = Some(0);
        st.record("suno", s);
        let now = t("2026-12-07T12:00:00Z");
        let vs = views(&cfg, &st, &[], now);
        let o = outages(&vs, &cfg, now);
        let got: Vec<(&str, Empty, String)> = o
            .iter()
            .map(|o| (o.abbr.as_str(), o.empty, format_wait(o.wait_secs.unwrap())))
            .collect();
        assert_eq!(
            got,
            vec![
                ("SU", Empty::Downloads, "5d".to_string()),
                ("ME", Empty::Credits, "4d".to_string()),
            ]
        );
        assert!(o.iter().all(|o| !o.long));

        cfg.notify_exclude = vec!["suno".into()];
        let left: Vec<String> = outages(&vs, &cfg, now).into_iter().map(|o| o.key).collect();
        assert_eq!(left, vec!["meshy".to_string()]);
    }

    #[test]
    fn api_answers_parse() {
        let now = t("2026-12-07T00:00:00Z");
        let el = parse_elevenlabs(
            &serde_json::json!({"character_count": 81400, "character_limit": 122600,
                "next_character_count_reset_unix": 1_798_418_940, "tier": "creator"}),
            now,
        )
        .unwrap();
        assert_eq!(el.left, 41_200);
        assert_eq!(el.next_reset, Some(t("2026-12-28T00:49:00Z")));
        let m = parse_meshy(&serde_json::json!({"balance": 27}), now).unwrap();
        assert_eq!(m.left, 27);
        assert!(parse_meshy(&serde_json::json!({}), now).is_err());
    }

    #[test]
    fn numbers_get_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(41_200), "41,200");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }

    #[test]
    fn abbreviations_and_waits() {
        let mut v = view(
            "elevenlabs",
            &CreditConfig::default(),
            None,
            &[],
            Utc::now(),
        );
        assert_eq!(v.abbr(), "EL");
        v.name = "Suno".into();
        assert_eq!(v.abbr(), "SU");
        assert_eq!(format_wait(20 * 86_400 + 5), "20d");
        assert_eq!(format_wait(5 * 3600 + 1), "5h");
        assert_eq!(format_wait(10), "1m");
    }
}
