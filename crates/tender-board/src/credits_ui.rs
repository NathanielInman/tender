//! Drawer widgets for monthly credit services: cards, the resets timeline, the detail view and
//! the spend rows of the ledger.

use bar_anchor::palette::{self, unit};
use bar_anchor::widgets::{self, Status, label, set_status, wrapped};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Utc};
use gtk::prelude::*;
use std::rc::Rc;
use tender_core::antigravity::AntigravityStatus;
use tender_core::credits::{
    Empty, Freshness, ResetSource, ServiceView, Spend, format_wait, format_when, thousands,
};

/// The shared palette, for what cairo draws.
const FROST: (f64, f64, f64) = unit(palette::FROST);
const CAUTION: (f64, f64, f64) = unit(palette::CAUTION);
const DIM: (f64, f64, f64) = unit(palette::DIM);
const GO: (f64, f64, f64) = unit(palette::GO);
const FG: (f64, f64, f64) = unit(palette::FG);

pub type OnKey = Rc<dyn Fn(&str)>;

fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

fn spacer() -> gtk::Box {
    let b = hbox(0);
    b.set_hexpand(true);
    b
}

/// A meter in the color of a label's `tone` class: `frost`, `caution`, `stop` or `dim`.
pub fn meter(fraction: f64, tone: &str) -> gtk::LevelBar {
    let m = widgets::meter(fraction, false);
    set_status(
        &m,
        match tone {
            "caution" => Status::Caution,
            "stop" => Status::Stop,
            "dim" => Status::Idle,
            _ => Status::Frost,
        },
    );
    m
}

fn fraction(left: Option<u64>, limit: Option<u64>) -> f64 {
    match (left, limit) {
        (Some(l), Some(m)) if m > 0 => l as f64 / m as f64,
        _ => 0.0,
    }
}

fn amount(left: Option<u64>, limit: Option<u64>) -> String {
    match (left, limit) {
        (Some(l), Some(m)) => format!("{} / {}", thousands(l), thousands(m)),
        (Some(l), None) => thousands(l),
        (None, Some(m)) => format!("? / {}", thousands(m)),
        (None, None) => "?".into(),
    }
}

/// The color of a service's numbers: dim when not to be trusted, caution when empty.
fn tone(v: &ServiceView, which: Empty) -> &'static str {
    if matches!(v.freshness, Freshness::Stale | Freshness::Unknown) {
        "dim"
    } else if v.empty == Some(which) {
        "caution"
    } else {
        "frost"
    }
}

fn pill(v: &ServiceView, now: DateTime<Utc>) -> gtk::Label {
    let age = v
        .read_at
        .map(|t| format_wait((now - t).num_seconds()))
        .unwrap_or_default();
    let (text, class) = match v.freshness {
        Freshness::Live => ("LIVE".to_string(), "frost"),
        Freshness::Reported => (format!("REPORTED {age}"), "violet"),
        Freshness::Stale => (format!("STALE {age}"), "idle"),
        Freshness::Assumed => ("ASSUMED".to_string(), "assumed"),
        Freshness::Unknown => ("NEVER READ".to_string(), "idle"),
    };
    let l = label(&text, &["badge", class]);
    l.set_valign(gtk::Align::Center);
    l
}

pub fn reset_text(v: &ServiceView, now: DateTime<Utc>) -> String {
    match (v.next_reset, v.reset_source) {
        (Some(t), ResetSource::Learned) => format!(
            "Refills ~{} ({})",
            format_when(t),
            format_wait((t - now).num_seconds())
        ),
        (Some(t), _) => format!(
            "Resets {} ({})",
            format_when(t),
            format_wait((t - now).num_seconds())
        ),
        (None, _) => "Reset day not set".into(),
    }
}

fn status_text(v: &ServiceView, now: DateTime<Utc>) -> (String, bool) {
    let live = v.reader != "manual";
    match v.freshness {
        Freshness::Unknown if live => ("Never read · r reads it".into(), false),
        Freshness::Unknown => (format!("Never read · tender credits set {}", v.key), false),
        Freshness::Assumed => ("Reset passed · assumed full".into(), false),
        Freshness::Stale => (
            format!(
                "Last read {}",
                v.read_at
                    .map(|t| t.with_timezone(&Local).format("%b %-d").to_string())
                    .unwrap_or_default()
            ),
            false,
        ),
        _ => match (v.projected_at_reset, v.costs.first(), v.left) {
            (Some(p), _, _) if p < 0 => ("Runs out before the reset".into(), true),
            (Some(_), _, _) => ("On pace to last the cycle".into(), false),
            (None, Some(c), Some(l)) => (
                format!("≈ {} × {}", thousands(l / c.credits), c.label),
                false,
            ),
            _ => (
                format!(
                    "Read {} ago",
                    v.read_at
                        .map(|t| format_wait((now - t).num_seconds()))
                        .unwrap_or_default()
                ),
                false,
            ),
        },
    }
}

fn notes(v: &ServiceView) -> Vec<gtk::Label> {
    let mut out = Vec::new();
    if let Some(t) = v.refilled_early {
        out.push(wrapped(
            &format!(
                "Refilled early, {}. The countdown moved to the next cycle.",
                format_when(t)
            ),
            &["small", "dim"],
            None,
        ));
    }
    if let Some(t) = v.overdue_since {
        out.push(wrapped(
            &format!(
                "Refill overdue: expected {}, but a later reading still showed the old balance.",
                format_when(t)
            ),
            &["small", "caution"],
            None,
        ));
    }
    if let Some(s) = &v.suggestion {
        out.push(wrapped(s, &["small", "dim"], None));
    }
    out
}

fn clickable(w: &gtk::Box, key: &str, on_open: &OnKey) {
    w.add_css_class("clickable");
    w.set_cursor_from_name(Some("pointer"));
    let click = gtk::GestureClick::new();
    let (key, on_open) = (key.to_string(), on_open.clone());
    click.connect_released(move |_, _, _, _| on_open(&key));
    w.add_controller(click);
}

pub fn service_card(v: &ServiceView, now: DateTime<Utc>, on_open: &OnKey) -> gtk::Box {
    let card = vbox(6);
    card.add_css_class("tile");
    if matches!(v.freshness, Freshness::Stale | Freshness::Unknown) {
        card.add_css_class("faded");
    }
    let has_dl = v.dl_limit.is_some() || v.dl_left.is_some();

    let top = hbox(6);
    top.append(&label(&v.name, &["meter-title"]));
    top.append(&pill(v, now));
    top.append(&spacer());
    if has_dl {
        top.append(&label(v.plan.as_deref().unwrap_or(""), &["small", "dim"]));
    } else {
        top.append(&label(
            &amount(v.left, v.limit),
            &["meter-val", tone(v, Empty::Credits)],
        ));
    }
    card.append(&top);

    if has_dl {
        let grid = gtk::Grid::new();
        grid.set_column_spacing(8);
        grid.set_row_spacing(6);
        let rows = [
            ("Credits", v.left, v.limit, Empty::Credits),
            ("Downloads", v.dl_left, v.dl_limit, Empty::Downloads),
        ];
        for (i, (name, left, limit, which)) in rows.into_iter().enumerate() {
            let row = i as i32;
            let n = label(name, &["small", "dim"]);
            n.set_width_chars(9);
            grid.attach(&n, 0, row, 1, 1);
            let b = meter(fraction(left, limit), tone(v, which));
            b.set_hexpand(true);
            b.set_valign(gtk::Align::Center);
            grid.attach(&b, 1, row, 1, 1);
            let val = label(&amount(left, limit), &["meter-val", tone(v, which)]);
            val.set_xalign(1.0);
            grid.attach(&val, 2, row, 1, 1);
        }
        card.append(&grid);
    } else {
        card.append(&meter(fraction(v.left, v.limit), tone(v, Empty::Credits)));
    }

    let bottom = hbox(6);
    let (status, warn) = status_text(v, now);
    let l = label(&status, &["small", if warn { "caution" } else { "dim" }]);
    l.set_hexpand(true);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    bottom.append(&l);
    bottom.append(&label(&reset_text(v, now), &["small", "dim"]));
    card.append(&bottom);
    for n in notes(v) {
        card.append(&n);
    }
    clickable(&card, &v.key, on_open);
    card
}

// ---- Resets tab ----------------------------------------------------------------------------

fn month_bounds(now: DateTime<Utc>) -> (NaiveDate, u32) {
    let d = now.with_timezone(&Local).date_naive();
    let first = d.with_day(1).unwrap_or(d);
    let next = first
        .checked_add_months(chrono::Months::new(1))
        .unwrap_or(first);
    (first, (next - first).num_days() as u32)
}

/// Where a moment falls across this month, 0.0 to 1.0 (clamped).
fn month_pos(t: DateTime<Utc>, first: NaiveDate, days: u32) -> f64 {
    let local = t.with_timezone(&Local).naive_local();
    let start = first.and_hms_opt(0, 0, 0).unwrap_or_default();
    ((local - start).num_seconds() as f64 / (f64::from(days) * 86_400.0)).clamp(0.0, 1.0)
}

fn lane(v: &ServiceView, now: DateTime<Utc>) -> gtk::Widget {
    let (first, days) = month_bounds(now);
    let Some(reset) = v.next_reset else {
        let l = label("reset day not set", &["small", "dim", "lane-unset"]);
        l.set_xalign(0.5);
        l.set_hexpand(true);
        return l.upcast();
    };
    let today = month_pos(now, first, days);
    let at = month_pos(reset, first, days);
    let beyond =
        reset.with_timezone(&Local).date_naive() >= first + Duration::days(i64::from(days));
    let dashed = v.reset_source == ResetSource::Learned;
    let area = gtk::DrawingArea::new();
    area.set_content_height(14);
    area.set_hexpand(true);
    area.set_draw_func(move |_, cr, w, h| {
        let (w, h) = (f64::from(w), f64::from(h));
        let (x0, x1) = (today * w, at * w);
        cr.set_source_rgba(FROST.0, FROST.1, FROST.2, 0.35);
        cr.rectangle(x0, h / 2.0 - 3.0, (x1 - x0).max(2.0), 6.0);
        let _ = cr.fill();
        if !beyond {
            let c = if dashed { CAUTION } else { FROST };
            cr.set_source_rgb(c.0, c.1, c.2);
            cr.set_line_width(2.0);
            if dashed {
                cr.set_dash(&[3.0, 2.0], 0.0);
            }
            cr.move_to(x1.min(w - 1.0), 0.0);
            cr.line_to(x1.min(w - 1.0), h);
            let _ = cr.stroke();
        }
    });
    area.upcast()
}

fn day_header(now: DateTime<Utc>) -> gtk::DrawingArea {
    let (first, days) = month_bounds(now);
    let today = now.with_timezone(&Local).day();
    let area = gtk::DrawingArea::new();
    area.set_content_height(12);
    area.set_hexpand(true);
    area.set_draw_func(move |_, cr, w, _| {
        let w = f64::from(w);
        cr.select_font_face(
            "monospace",
            gtk::cairo::FontSlant::Normal,
            gtk::cairo::FontWeight::Normal,
        );
        cr.set_font_size(9.0);
        for d in [1, 8, 15, 22, 29, today] {
            if d > days || (d != today && d.abs_diff(today) < 3) {
                continue;
            }
            let x = (f64::from(d) - 1.0) / f64::from(days) * w;
            let c = if d == today { FROST } else { DIM };
            cr.set_source_rgb(c.0, c.1, c.2);
            cr.move_to(x, 10.0);
            let _ = cr.show_text(&d.to_string());
        }
        let _ = first;
    });
    area
}

pub fn resets(
    views: &[ServiceView],
    agy: &AntigravityStatus,
    now: DateTime<Utc>,
    on_open: &OnKey,
) -> Vec<gtk::Widget> {
    let mut out: Vec<gtk::Widget> = Vec::new();

    let cal = vbox(8);
    cal.add_css_class("tile");
    let head = hbox(6);
    let month = now
        .with_timezone(&Local)
        .format("%B %Y")
        .to_string()
        .to_uppercase();
    head.append(&label(&month, &["section"]));
    head.append(&spacer());
    head.append(&label(
        &format!("today {}", now.with_timezone(&Local).format("%a %-d")),
        &["small", "frost"],
    ));
    cal.append(&head);
    let grid = gtk::Grid::new();
    grid.set_column_spacing(8);
    grid.set_row_spacing(9);
    grid.attach(&day_header(now), 1, 0, 1, 1);
    for (i, v) in views.iter().enumerate() {
        let n = label(&v.name, &["small"]);
        n.set_width_chars(10);
        n.set_ellipsize(gtk::pango::EllipsizeMode::End);
        grid.attach(&n, 0, i as i32 + 1, 1, 1);
        grid.attach(&lane(v, now), 1, i as i32 + 1, 1, 1);
    }
    cal.append(&grid);
    let legend = hbox(14);
    for text in ["▎known", "┆guessed", "▬ days left to spend"] {
        legend.append(&label(text, &["small", "dim"]));
    }
    cal.append(&legend);
    out.push(cal.upcast());

    out.push(label("NEXT REFILLS", &["section"]).upcast());
    let list = vbox(6);
    struct Row {
        at: Option<DateTime<Utc>>,
        when: String,
        what: String,
        sub: String,
        wait: String,
        key: Option<String>,
        guess: bool,
    }
    let mut rows: Vec<Row> = Vec::new();
    if let Some(r) = agy.reset_at.filter(|r| *r > now) {
        rows.push(Row {
            at: Some(r),
            when: r.with_timezone(&Local).format("%H:%M").to_string(),
            what: "Antigravity 5h".into(),
            sub: format!("rolling window, ~{} images", agy.estimated_cap),
            wait: format_wait((r - now).num_seconds()),
            key: None,
            guess: false,
        });
    }
    for v in views {
        let full = match (v.limit, v.dl_limit) {
            (Some(l), Some(d)) => format!("{}: {} + {d} dl", v.name, thousands(l)),
            (Some(l), None) => format!("{}: {}", v.name, thousands(l)),
            _ => v.name.clone(),
        };
        let sub = match v.reset_source {
            ResetSource::Api => "from the API".to_string(),
            ResetSource::Config => match v.refilled_early {
                Some(t) => format!("came early last time ({})", format_when(t)),
                None => "reset_day in config.toml".into(),
            },
            ResetSource::Learned => "learned from a refill".into(),
            ResetSource::Unknown => "set reset_day in config.toml".into(),
        };
        rows.push(Row {
            at: v.next_reset,
            when: v
                .next_reset
                .map(|t| t.with_timezone(&Local).format("%b %-d").to_string())
                .unwrap_or_else(|| "?".into()),
            what: full,
            sub,
            wait: v.secs_to_reset(now).map(format_wait).unwrap_or_default(),
            key: Some(v.key.clone()),
            guess: v.reset_source == ResetSource::Learned,
        });
    }
    rows.sort_by_key(|r| (r.at.is_none(), r.at));
    for r in rows {
        let row = gtk::Grid::new();
        row.add_css_class("ledger-row");
        row.add_css_class("well");
        row.set_column_spacing(8);
        let when = label(
            &if r.guess {
                format!("~{}", r.when)
            } else {
                r.when
            },
            &["meter-val", if r.guess { "caution" } else { "frost" }],
        );
        when.set_width_chars(8);
        row.attach(&when, 0, 0, 1, 2);
        let what = label(&r.what, &["meter-title"]);
        what.set_hexpand(true);
        what.set_ellipsize(gtk::pango::EllipsizeMode::End);
        row.attach(&what, 1, 0, 1, 1);
        let sub = label(&r.sub, &["small", "dim"]);
        sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        row.attach(&sub, 1, 1, 1, 1);
        let wait = label(&r.wait, &["small", "frost"]);
        wait.set_xalign(1.0);
        row.attach(&wait, 2, 0, 1, 2);
        if let Some(k) = &r.key {
            let wrap = vbox(0);
            wrap.append(&row);
            clickable(&wrap, k, on_open);
            list.append(&wrap);
        } else {
            list.append(&row);
        }
    }
    out.push(list.upcast());

    let paced: Vec<&ServiceView> = views
        .iter()
        .filter(|v| v.projected_at_reset.is_some())
        .collect();
    if !paced.is_empty() {
        out.push(label("LEFT WHEN IT REFILLS", &["section"]).upcast());
        let card = vbox(7);
        card.add_css_class("tile");
        for v in paced {
            let row = hbox(8);
            let what = label(&format!("{}, at this week's pace", v.name), &["small"]);
            what.set_hexpand(true);
            row.append(&what);
            let p = v.projected_at_reset.unwrap_or(0);
            let (text, cls) = if p >= 0 {
                (format!("~{} spare", thousands(p as u64)), "frost")
            } else {
                ("runs out first".to_string(), "caution")
            };
            row.append(&label(&text, &["meter-val", cls]));
            card.append(&row);
        }
        card.append(&wrapped(
            "Monthly credits lapse at the refill unless the plan rolls them over.",
            &["small", "dim"],
            None,
        ));
        out.push(card.upcast());
    }
    out
}

// ---- Detail view ---------------------------------------------------------------------------

fn chart(v: &ServiceView, now: DateTime<Utc>) -> gtk::DrawingArea {
    let points: Vec<(DateTime<Utc>, u64)> = v.history.clone();
    let start = v
        .cycle_start
        .or_else(|| points.first().map(|p| p.0))
        .unwrap_or(now - Duration::days(30));
    let end = v.next_reset.unwrap_or(now + Duration::days(1)).max(now);
    let top = v
        .limit
        .unwrap_or(0)
        .max(points.iter().map(|p| p.1).max().unwrap_or(1))
        .max(1) as f64;
    let (left, projected) = (v.left, v.projected_at_reset);
    let area = gtk::DrawingArea::new();
    area.set_content_height(112);
    area.set_hexpand(true);
    area.set_draw_func(move |_, cr, w, h| {
        let (w, h) = (f64::from(w), f64::from(h));
        let span = (end - start).num_seconds().max(1) as f64;
        let x = |t: DateTime<Utc>| {
            4.0 + ((t - start).num_seconds() as f64 / span).clamp(0.0, 1.0) * (w - 8.0)
        };
        let y = |n: f64| 6.0 + (1.0 - (n / top).clamp(0.0, 1.0)) * (h - 14.0);
        cr.set_source_rgba(FG.0, FG.1, FG.2, 0.12);
        cr.set_line_width(1.0);
        cr.move_to(4.0, y(0.0));
        cr.line_to(w - 4.0, y(0.0));
        let _ = cr.stroke();
        cr.set_source_rgba(FROST.0, FROST.1, FROST.2, 0.35);
        cr.set_dash(&[2.0, 3.0], 0.0);
        cr.move_to(x(now), 0.0);
        cr.line_to(x(now), h);
        let _ = cr.stroke();
        cr.set_dash(&[], 0.0);
        cr.set_source_rgb(FROST.0, FROST.1, FROST.2);
        cr.set_line_width(2.0);
        for (i, (t, n)) in points.iter().enumerate() {
            if i == 0 {
                cr.move_to(x(*t), y(*n as f64));
            } else {
                cr.line_to(x(*t), y(*n as f64));
            }
        }
        if let Some(l) = left {
            if points.is_empty() {
                cr.move_to(x(now), y(l as f64));
            } else {
                cr.line_to(x(now), y(l as f64));
            }
        }
        let _ = cr.stroke();
        if let (Some(l), Some(p)) = (left, projected) {
            cr.set_source_rgba(FROST.0, FROST.1, FROST.2, 0.6);
            cr.set_dash(&[4.0, 4.0], 0.0);
            cr.move_to(x(now), y(l as f64));
            cr.line_to(x(end), y(p.max(0) as f64));
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
            let c = if p >= 0 { GO } else { CAUTION };
            cr.set_source_rgb(c.0, c.1, c.2);
            cr.arc(
                x(end) - 3.0,
                y(p.max(0) as f64),
                3.0,
                0.0,
                std::f64::consts::TAU,
            );
            let _ = cr.stroke();
        }
        if let Some(l) = left {
            cr.set_source_rgb(FROST.0, FROST.1, FROST.2);
            cr.arc(x(now), y(l as f64), 3.5, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        }
    });
    area
}

pub struct DetailActions {
    pub back: Rc<dyn Fn()>,
    pub read: Rc<dyn Fn(&str)>,
    pub open: Rc<dyn Fn(&str)>,
}

/// A button for an `.actions` row.
fn action(text: &str, f: impl Fn() + 'static) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    b.set_focus_on_click(false);
    b.connect_clicked(move |_| f());
    b
}

pub fn detail(v: &ServiceView, now: DateTime<Utc>, acts: &DetailActions) -> Vec<gtk::Widget> {
    let mut out: Vec<gtk::Widget> = Vec::new();
    let head = hbox(8);
    head.add_css_class("actions");
    let back = acts.back.clone();
    head.append(&action("‹ Overview", move || back()));
    head.append(&spacer());
    head.append(&pill(v, now));
    out.push(head.upcast());

    let big = vbox(8);
    big.add_css_class("tile");
    let row = hbox(8);
    row.append(&label(
        &v.left.map(thousands).unwrap_or_else(|| "?".into()),
        &["big-number"],
    ));
    let of = label(
        &v.limit
            .map(|l| format!("of {} left", thousands(l)))
            .unwrap_or_else(|| "left".into()),
        &["small", "dim"],
    );
    of.set_valign(gtk::Align::End);
    of.set_hexpand(true);
    row.append(&of);
    // The headline is the credit balance: an empty downloads meter shows on its own row.
    let (verdict, cls) = match (v.empty, v.projected_at_reset) {
        (Some(Empty::Credits), _) => ("empty", "caution"),
        (None, Some(p)) if p < 0 => ("runs out first", "caution"),
        (None, Some(_)) => ("lasts the cycle", "go"),
        _ => ("", "dim"),
    };
    let verdict = label(verdict, &["small", cls]);
    verdict.set_valign(gtk::Align::End);
    row.append(&verdict);
    big.append(&row);
    big.append(&meter(fraction(v.left, v.limit), tone(v, Empty::Credits)));
    let sub = hbox(6);
    let can = match (v.left, v.costs.as_slice()) {
        (Some(l), [a, b, ..]) => format!(
            "≈ {} × {} or {} × {}",
            thousands(l / a.credits),
            a.label,
            thousands(l / b.credits),
            b.label
        ),
        (Some(l), [a]) => format!("≈ {} × {}", thousands(l / a.credits), a.label),
        _ => String::new(),
    };
    let can = label(&can, &["small", "dim"]);
    can.set_hexpand(true);
    can.set_ellipsize(gtk::pango::EllipsizeMode::End);
    sub.append(&can);
    if let (Some(l), Some(m)) = (v.left, v.limit)
        && m > 0
    {
        sub.append(&label(
            &format!("{}% spent", 100 - (l * 100 / m).min(100)),
            &["small", "dim"],
        ));
    }
    big.append(&sub);
    if let (Some(dl), Some(dm)) = (v.dl_left, v.dl_limit) {
        let r = hbox(8);
        let n = label("Downloads", &["small", "dim"]);
        n.set_hexpand(true);
        r.append(&n);
        r.append(&label(
            &format!("{dl} / {dm}"),
            &["meter-val", tone(v, Empty::Downloads)],
        ));
        big.append(&r);
    }
    out.push(big.upcast());

    let since = v
        .cycle_start
        .map(|t| {
            t.with_timezone(&Local)
                .format("%b %-d")
                .to_string()
                .to_uppercase()
        })
        .unwrap_or_else(|| "THIS CYCLE".into());
    let until = v
        .next_reset
        .map(|t| {
            t.with_timezone(&Local)
                .format("%b %-d")
                .to_string()
                .to_uppercase()
        })
        .unwrap_or_else(|| "?".into());
    out.push(label(&format!("BALANCE · {since} TO {until}"), &["section"]).upcast());
    let chart_card = vbox(6);
    chart_card.add_css_class("tile");
    chart_card.append(&chart(v, now));
    let pace = match (v.pace_per_day, v.projected_at_reset) {
        (Some(p), Some(e)) if e >= 0 => format!(
            "{} a day this week, which ends the cycle near {}.",
            thousands(p.round() as u64),
            thousands(e as u64)
        ),
        (Some(p), Some(_)) => format!(
            "{} a day this week runs out before the reset.",
            thousands(p.round() as u64)
        ),
        _ if v.history.len() < 2 => {
            "Each reading adds a point; the pace shows after half a day of them.".into()
        }
        _ => "Not enough readings this week for a pace.".into(),
    };
    chart_card.append(&wrapped(&pace, &["small", "dim"], None));
    out.push(chart_card.upcast());

    out.push(label("RESET", &["section"]).upcast());
    let grid = gtk::Grid::new();
    grid.add_css_class("tile");
    grid.set_column_spacing(12);
    grid.set_row_spacing(6);
    let mut rows: Vec<(String, String)> = Vec::new();
    if let Some(t) = v.next_reset {
        rows.push(("Next".into(), format_when(t)));
        rows.push(("In".into(), format_wait((t - now).num_seconds())));
    }
    rows.push((
        "From".into(),
        match v.reset_source {
            ResetSource::Api => "the service's API".into(),
            ResetSource::Config => format!("reset_day in [credits.{}]", v.key),
            ResetSource::Learned => "a refill tender saw".into(),
            ResetSource::Unknown => format!("not set: add reset_day to [credits.{}]", v.key),
        },
    ));
    rows.push((
        "Balance".into(),
        if v.reader == "manual" {
            format!("reported: tender credits set {}", v.key)
        } else {
            format!("read from the {} API through broker", v.name)
        },
    ));
    if v.spent_since_read > 0 {
        rows.push((
            "Since".into(),
            format!(
                "{} reported spent since the reading",
                thousands(v.spent_since_read)
            ),
        ));
    }
    for (i, (k, val)) in rows.into_iter().enumerate() {
        grid.attach(&label(&k, &["small", "dim"]), 0, i as i32, 1, 1);
        let l = wrapped(&val, &["small"], None);
        l.set_hexpand(true);
        grid.attach(&l, 1, i as i32, 1, 1);
    }
    out.push(grid.upcast());
    for n in notes(v) {
        out.push(n.upcast());
    }

    if !v.costs.is_empty() {
        out.push(label("WHAT A JOB COSTS", &["section"]).upcast());
        let tiles = gtk::Grid::new();
        tiles.set_column_spacing(6);
        tiles.set_row_spacing(6);
        tiles.set_column_homogeneous(true);
        for (i, c) in v.costs.iter().take(6).enumerate() {
            let t = vbox(2);
            t.add_css_class("tile");
            t.append(&label(&thousands(c.credits), &["meter-val"]));
            let l = label(&c.label, &["small", "dim"]);
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            t.append(&l);
            tiles.attach(&t, (i % 3) as i32, (i / 3) as i32, 1, 1);
        }
        out.push(tiles.upcast());
    }

    let buttons = hbox(6);
    buttons.add_css_class("actions");
    buttons.set_homogeneous(true);
    if v.reader != "manual" {
        let (read, key) = (acts.read.clone(), v.key.clone());
        buttons.append(&action("Read now", move || read(&key)));
    }
    if v.url.is_some() {
        let (open, key) = (acts.open.clone(), v.key.clone());
        buttons.append(&action("Open usage page", move || open(&key)));
    }
    if buttons.first_child().is_some() {
        out.push(buttons.upcast());
    }
    out
}

// ---- Ledger --------------------------------------------------------------------------------

/// One credit spend as a ledger row: tag, what, when, amount.
pub fn spend_row(s: &Spend, abbr: &str) -> gtk::Box {
    let row = hbox(8);
    row.add_css_class("ledger-row");
    row.add_css_class("well");
    let tag = label(abbr, &["abbr"]);
    tag.set_valign(gtk::Align::Center);
    row.append(&tag);
    let text = vbox(0);
    text.set_hexpand(true);
    let what = label(s.what.as_deref().unwrap_or("spent"), &["small"]);
    what.set_ellipsize(gtk::pango::EllipsizeMode::End);
    text.append(&what);
    let when = s.ts.with_timezone(&Local).format("%H:%M").to_string();
    let sub = match &s.tag {
        Some(t) => format!("{when} · {t}"),
        None => when,
    };
    text.append(&label(&sub, &["small", "dim"]));
    row.append(&text);
    let amount = match (s.credits, s.downloads) {
        (c, 0) => format!("{} cr", thousands(c)),
        (0, d) => format!("{d} dl"),
        (c, d) => format!("{} cr · {d} dl", thousands(c)),
    };
    let a = label(&amount, &["meter-val", "frost"]);
    a.set_valign(gtk::Align::Center);
    row.append(&a);
    row
}

/// `TODAY`, `YESTERDAY`, else `DEC 5`.
pub fn day_label(t: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let d = t.with_timezone(&Local).date_naive();
    let today = now.with_timezone(&Local).date_naive();
    if d == today {
        "TODAY".into()
    } else if Some(d) == today.pred_opt() {
        "YESTERDAY".into()
    } else {
        d.format("%b %-d").to_string().to_uppercase()
    }
}

/// What a service used this cycle, in its own unit.
pub fn cycle_use(v: &ServiceView) -> (String, String) {
    let since = v
        .cycle_start
        .map(|t| format!("since {}", t.with_timezone(&Local).format("%b %-d")))
        .unwrap_or_else(|| "this cycle".into());
    let used = match (v.left, v.limit, v.freshness) {
        (_, _, Freshness::Unknown) => return ("never read".into(), "?".into()),
        (Some(l), Some(m), _) => format!("{} cr", thousands(m.saturating_sub(l))),
        _ => "?".into(),
    };
    let dl = match (v.dl_left, v.dl_limit) {
        (Some(l), Some(m)) => format!(" · {} dl", m.saturating_sub(l)),
        _ => String::new(),
    };
    (since, format!("{used}{dl}"))
}
