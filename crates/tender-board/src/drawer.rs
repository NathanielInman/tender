//! GTK4 Layer-Shell drawer UI for `tender`: Overview, Resets, Ledger and a detail view per
//! credit service.

use crate::credits_ui::{self, DetailActions, OnKey};
use async_channel::Sender;
use bar_anchor::Anchor;
use bar_anchor::drawer::{Close, Drawer, Options, ToggleAction};
use bar_anchor::look;
use bar_anchor::widgets::{Status, set_status};
use chrono::{Local, Utc};
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tender_core::Ctx;
use tender_core::antigravity::TranscriptScanner;
use tender_core::config::{Config, NotifyMode};
use tender_core::credits::outages;
use tender_core::lamp::{
    Lamp, Level, SPARK, batch_line, format_duration_hm, format_local_hhmm, fuel, outage_line,
};
use tender_core::ledger::LedgerEntry;
use tender_core::models::resolve_model;
use tender_core::paths::Paths;
use tender_core::snapshot::Snapshot;

const DRAWER_MAX_HEIGHT: f64 = 0.80;
const DRAWER_GAP: f64 = 8.0;
const LEDGER_ROWS: usize = 12;

/// Tender's own widgets; the rest is the look every drawer shares.
const APP_CSS: &str = include_str!("style.css");

pub enum Msg {
    OtherDrawerOpened,
    Control { cmd: String, anchor: Option<Anchor> },
    Refresh,
    Restyle,
    Notice(String, bool),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Overview,
    Resets,
    Ledger,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Overview, Tab::Resets, Tab::Ledger];
    fn label(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Resets => "Resets",
            Tab::Ledger => "Ledger",
        }
    }
}

/// The drawer's contents and what it does; [`Drawer`] is the window they open in.
pub struct Board {
    d: Rc<Drawer>,
    tx: Sender<Msg>,
    paths: Paths,
    cfg: RefCell<Config>,
    /// What is on screen, so a refresh that changes nothing leaves the widgets alone.
    shown: RefCell<Option<String>>,
    scanner: RefCell<TranscriptScanner>,
    tab: Cell<Tab>,
    tabs: Vec<(Tab, gtk::Button)>,
    /// The credit service whose detail view is open, over the current tab.
    detail: RefCell<Option<String>>,
    /// Ledger filter: `None` for everything, `nb` for Nano Banana, else a service key.
    filter: RefCell<Option<String>>,
    lamp: gtk::Label,
    sub: gtk::Label,
    chip: gtk::Label,
    notice: gtk::Label,
    content: gtk::Box,
    actions: gtk::Box,
    lock_button: gtk::Button,
    notice_timer: RefCell<Option<glib::SourceId>>,
    shooting: Cell<bool>,
}

pub(crate) fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    for c in classes {
        l.add_css_class(c);
    }
    l
}

pub(crate) fn wrapped(text: &str, classes: &[&str]) -> gtk::Label {
    let l = label(text, classes);
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    l
}

fn tender_exe() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("tender")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("tender"))
}

fn run_tender_bg(tx: Sender<Msg>, args: Vec<String>) {
    std::thread::spawn(move || {
        let res = std::process::Command::new(tender_exe())
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output();
        match res {
            Ok(out) if out.status.success() => {
                let _ = tx.send_blocking(Msg::Refresh);
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let msg = err
                    .lines()
                    .last()
                    .unwrap_or("command failed")
                    .trim()
                    .to_string();
                let _ = tx.send_blocking(Msg::Notice(msg, true));
            }
            Err(e) => {
                let _ = tx.send_blocking(Msg::Notice(format!("failed running tender: {e}"), true));
            }
        }
    });
}

impl Board {
    /// `shot` builds a plain window for a screenshot, outside the one-drawer group.
    pub fn new(app: &gtk::Application, tx: Sender<Msg>, shot: bool) -> Rc<Self> {
        let paths = Paths::from_env();
        let cfg = Config::load(&paths.config_file()).unwrap_or_default();

        let lamp = label(SPARK, &["lamp", "idle"]);
        lamp.set_valign(gtk::Align::Center);
        let brand = label("TENDER", &["brand"]);
        let sub = label("Generation fuel", &["sub"]);
        sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let who = gtk::Box::new(gtk::Orientation::Vertical, 0);
        who.set_hexpand(true);
        who.append(&brand);
        who.append(&sub);
        let chip = label("IDLE", &["chip", "idle"]);
        chip.set_valign(gtk::Align::Center);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        header.add_css_class("header");
        header.append(&lamp);
        header.append(&who);
        header.append(&chip);

        let notice = wrapped("", &["notice"]);
        notice.set_visible(false);

        let tabrow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tabrow.add_css_class("tabs");
        tabrow.set_homogeneous(true);
        let tabs: Vec<(Tab, gtk::Button)> = Tab::ALL
            .iter()
            .map(|t| {
                let b = gtk::Button::with_label(t.label());
                b.set_focus_on_click(false);
                tabrow.append(&b);
                (*t, b)
            })
            .collect();

        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_hscrollbar_policy(gtk::PolicyType::Never);
        scroll.set_propagate_natural_height(true);
        // The buttons live outside what a refresh rebuilds, so a press held across one still lands.
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.add_css_class("actions");
        let lock_button = gtk::Button::with_label("Lock API");
        let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
        body.append(&content);
        body.append(&actions);
        scroll.set_child(Some(&body));

        let foot = label(
            "1-3 tabs · click a service · r read balances · l lock · Esc",
            &["footer"],
        );

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
        panel.add_css_class("panel");
        panel.append(&header);
        panel.append(&notice);
        panel.append(&tabrow);
        panel.append(&scroll);
        panel.append(&foot);

        let width = cfg.bar.drawer_width.max(368);
        let defaults = Options::new("tender", "Tender");
        let d = Drawer::new(
            app,
            &panel,
            Options {
                layer: defaults.layer && !shot,
                plain_size: (width + 48, 1000),
                join_drawers: !shot,
                width: f64::from(width),
                max_height: DRAWER_MAX_HEIGHT,
                gap: DRAWER_GAP,
                ..defaults
            },
        );
        look::install(d.window(), "tender", APP_CSS, Some(paths.style_file()));
        look::set_font(cfg.theme_sync.font.as_deref());

        let board = Rc::new(Self {
            d,
            tx,
            paths,
            cfg: RefCell::new(cfg),
            shown: RefCell::new(None),
            scanner: RefCell::new(TranscriptScanner::default()),
            tab: Cell::new(Tab::Overview),
            tabs,
            detail: RefCell::new(None),
            filter: RefCell::new(None),
            lamp,
            sub,
            chip,
            notice,
            content,
            actions,
            lock_button,
            notice_timer: RefCell::new(None),
            shooting: Cell::new(shot),
        });
        board.connect();
        board
    }

    fn connect(self: &Rc<Self>) {
        // Times on screen count down, and the 5h window and the API hold expire on their own.
        if !self.shooting.get() {
            let w = Rc::downgrade(self);
            self.d.every(Duration::from_secs(2), move || {
                if let Some(b) = w.upgrade() {
                    b.render();
                }
            });
        }
        for (tab, b) in &self.tabs {
            let w = Rc::downgrade(self);
            let tab = *tab;
            b.connect_clicked(move |_| {
                if let Some(d) = w.upgrade() {
                    d.set_tab(tab);
                }
            });
        }

        self.add_action(&self.lock_button, |d| d.send_cli(["lock-toggle"]));
        for (text, act) in [
            (
                "+$25",
                (|d: &Rc<Self>| d.send_cli(["topup", "25"])) as fn(&Rc<Self>),
            ),
            ("Billing", |d| d.send_cli(["open-billing"])),
            ("Read balances", |d| d.send_cli(["credits", "read"])),
        ] {
            self.add_action(&gtk::Button::with_label(text), act);
        }

        let keys = gtk::EventControllerKey::new();
        let w = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(d) = w.upgrade() else {
                return glib::Propagation::Proceed;
            };
            d.on_key(key)
        });
        self.d.window().add_controller(keys);
    }

    fn add_action(self: &Rc<Self>, button: &gtk::Button, act: fn(&Rc<Self>)) {
        button.set_focus_on_click(false);
        // Sharing the row by length, not evenly: four equal monospace buttons are wider than the panel.
        button.set_hexpand(true);
        let w = Rc::downgrade(self);
        button.connect_clicked(move |_| {
            if let Some(d) = w.upgrade() {
                act(&d);
            }
        });
        self.actions.append(button);
    }

    fn on_key(self: &Rc<Self>, key: gdk::Key) -> glib::Propagation {
        match key {
            gdk::Key::Escape => self.hide(Close::Escape),
            gdk::Key::_1 => self.set_tab(Tab::Overview),
            gdk::Key::_2 => self.set_tab(Tab::Resets),
            gdk::Key::_3 => self.set_tab(Tab::Ledger),
            gdk::Key::BackSpace => self.close_detail(),
            gdk::Key::l => self.send_cli(["lock-toggle"]),
            gdk::Key::b => self.send_cli(["open-billing"]),
            gdk::Key::r => match self.detail.borrow().clone() {
                Some(key) => self.send_cli(["credits".to_string(), "read".into(), key]),
                None => self.send_cli(["credits", "read"]),
            },
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    fn send_cli<I, S>(self: &Rc<Self>, args: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        if self.shooting.get() {
            return;
        }
        let vec: Vec<String> = args.into_iter().map(Into::into).collect();
        run_tender_bg(self.tx.clone(), vec);
    }

    pub fn handle(self: &Rc<Self>, msg: Msg) {
        match msg {
            Msg::OtherDrawerOpened => self.hide(Close::OtherDrawer),
            // The drawer has one view, so a toggle asks for the view it shows.
            Msg::Control { cmd, anchor } => match cmd.as_str() {
                "toggle" => match self.d.toggle(true) {
                    ToggleAction::Hide => self.hide(Close::Asked),
                    ToggleAction::Open | ToggleAction::Switch => self.open(anchor),
                    ToggleAction::Ignore => {}
                },
                "show" => self.open(anchor),
                "hide" => self.hide(Close::Asked),
                _ => self.open(anchor),
            },
            Msg::Refresh => {
                if self.d.is_open() {
                    self.render();
                }
            }
            Msg::Restyle => {
                let cfg = Config::load(&self.paths.config_file()).unwrap_or_default();
                look::set_font(cfg.theme_sync.font.as_deref());
                if self.d.is_open() {
                    self.reload();
                }
            }
            Msg::Notice(text, is_bad) => self.show_notice(&text, is_bad),
        }
    }

    fn show_notice(self: &Rc<Self>, text: &str, is_bad: bool) {
        if let Some(src) = self.notice_timer.take() {
            src.remove();
        }
        self.notice.set_text(text);
        if is_bad {
            self.notice.add_css_class("error");
        } else {
            self.notice.remove_css_class("error");
        }
        self.notice.set_visible(!text.is_empty());
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_secs(4), move || {
            if let Some(d) = w.upgrade() {
                // The source is gone once this returns; removing it later would panic.
                d.notice_timer.take();
                d.notice.set_visible(false);
            }
        });
        self.notice_timer.replace(Some(id));
    }

    fn open(self: &Rc<Self>, anchor: Option<Anchor>) {
        self.d.open(anchor, |_| self.render());
    }

    fn hide(&self, why: Close) {
        self.d.close(why);
    }

    /// Gives the mouse binds back to the compositor and quits.
    pub fn quit(&self, app: &gtk::Application) {
        self.d.quit(app);
    }

    fn set_tab(self: &Rc<Self>, tab: Tab) {
        let had_detail = self.detail.take().is_some();
        if tab != self.tab.get() || had_detail {
            self.tab.set(tab);
            self.render();
        }
    }

    fn close_detail(self: &Rc<Self>) {
        if self.detail.take().is_some() {
            self.render();
        }
    }

    /// Run `f` after the current event, so a click never rebuilds the widget it landed on.
    fn later(self: &Rc<Self>, f: impl FnOnce(&Rc<Self>) + 'static) {
        let w = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(d) = w.upgrade() {
                f(&d);
            }
        });
    }

    fn open_detail_fn(self: &Rc<Self>) -> OnKey {
        let w = Rc::downgrade(self);
        Rc::new(move |key: &str| {
            let key = key.to_string();
            if let Some(d) = w.upgrade() {
                d.later(move |d| {
                    d.detail.replace(Some(key));
                    d.render();
                });
            }
        })
    }

    fn clear_content(&self) {
        while let Some(child) = self.content.first_child() {
            self.content.remove(&child);
        }
    }

    fn update_header(&self, class: &str, chip: &str, cfg: &Config) {
        let status = status_of(class);
        set_status(&self.lamp, status);
        set_status(&self.chip, status);
        self.chip.set_text(chip);
        let services = cfg.credits.len();
        self.sub.set_text(&if services == 0 {
            format!(
                "NB2 included + {} Prepay",
                resolve_model(&cfg.default_model)
                    .map(|m| m.short_name)
                    .unwrap_or("API")
            )
        } else {
            format!("Generation fuel · {} services", services + 1)
        });
    }

    /// Rebuild even if nothing changed.
    fn reload(self: &Rc<Self>) {
        self.shown.take();
        self.render();
    }

    pub fn render(self: &Rc<Self>) {
        let now = Utc::now();
        let loaded = Ctx::from_env().and_then(|ctx| {
            let snap = Snapshot::load(&ctx, &mut self.scanner.borrow_mut(), now)?;
            Ok((ctx, snap))
        });
        let cur_tab = self.tab.get();
        // Everything drawn comes from these, and times are drawn to the minute.
        let extra = format!("{:?} {:?}", self.detail.borrow(), self.filter.borrow());
        let view = match &loaded {
            Ok((ctx, snap)) => format!(
                "{cur_tab:?} {extra} {} {:?} {snap:?}",
                now.timestamp() / 60,
                ctx.cfg
            ),
            Err(e) => format!("{cur_tab:?} {extra} {e:#}"),
        };
        if self.shown.borrow().as_ref() == Some(&view) {
            return;
        }
        self.shown.replace(Some(view));

        for (t, b) in &self.tabs {
            if *t == cur_tab {
                b.add_css_class("active");
            } else {
                b.remove_css_class("active");
            }
        }
        self.actions
            .set_visible(cur_tab == Tab::Overview && self.detail.borrow().is_none());
        self.clear_content();
        match loaded {
            Ok((ctx, snap)) => {
                self.render_snapshot(&ctx.cfg, &snap, now);
                self.cfg.replace(ctx.cfg);
            }
            Err(e) => {
                self.update_header(Level::Error.class(), "CAN'T READ STATE", &self.cfg.borrow());
                self.content.append(&wrapped(
                    &format!(
                        "{e:#}. Paid calls are refused until this is fixed. Run `tender doctor`."
                    ),
                    &["banner", "stop"],
                ));
            }
        }
    }

    fn render_snapshot(self: &Rc<Self>, cfg: &Config, snap: &Snapshot, now: chrono::DateTime<Utc>) {
        let wallet = &snap.wallet;
        let level = Level::of(snap, cfg, now);
        let chip = match level {
            Level::Error => "NEEDS FIXING",
            Level::ApiCritical => "API CAP WARNING",
            _ if wallet.api_locked => "API LOCKED",
            Level::ApiActive => "PAID API ACTIVE",
            Level::CreditsOut => "CREDITS OUT",
            Level::CreditsWait => "CREDITS EMPTY",
            Level::Ready => "CREDITS READY",
            Level::Spent => "ALL SPENT",
            Level::Locked => "API LOCKED",
            Level::Cooldown => "ON RESET",
            Level::Low => "LOW QUOTA",
            Level::Ok => "INCLUDED 5H",
            Level::Idle => "IDLE",
        };
        self.update_header(&Lamp::build(snap, cfg, now).class, chip, cfg);
        self.lock_button.set_label(if wallet.api_locked {
            "Unlock API"
        } else {
            "Lock API"
        });
        self.lock_button.remove_css_class("violet");
        self.lock_button.remove_css_class("caution");
        if wallet.api_locked {
            self.lock_button.add_css_class("violet");
        } else if wallet.api_active {
            self.lock_button.add_css_class("caution");
        }
        let detail = self.detail.borrow().clone();
        if let Some(key) = detail {
            if let Some(v) = snap.credits.iter().find(|v| v.key == key) {
                self.render_detail(v, now);
                return;
            }
            self.detail.take();
        }
        match self.tab.get() {
            Tab::Overview => self.render_overview(snap, cfg, now),
            Tab::Resets => {
                for w in credits_ui::resets(&snap.credits, &snap.agy, now, &self.open_detail_fn()) {
                    self.content.append(&w);
                }
            }
            Tab::Ledger => self.render_ledger(snap, now),
        }
    }

    fn render_banners(&self, snap: &Snapshot, cfg: &Config) {
        let wallet = &snap.wallet;
        if cfg.notify_mode == NotifyMode::Full {
            // What is ready to use, green; the rest is on the cards.
            for f in fuel(snap, cfg, Utc::now()).iter().filter(|f| f.ready) {
                self.content
                    .append(&wrapped(&format!("{}.", f.line), &["banner", "go"]));
            }
        } else {
            for o in outages(&snap.credits, cfg, Utc::now()) {
                self.content.append(&wrapped(
                    &format!("{}.", outage_line(&o, snap)),
                    &["banner", if o.long { "stop" } else { "caution" }],
                ));
            }
        }
        for p in &snap.credit_problems {
            self.content.append(&wrapped(
                &format!("{p}. Credit balances may be wrong; image calls are unaffected."),
                &["banner", "stop"],
            ));
        }
        for p in &snap.problems {
            self.content.append(&wrapped(
                &format!("{p}. Paid calls are refused until then."),
                &["banner", "stop"],
            ));
        }
        if wallet.api_locked {
            self.content.append(&wrapped(
                "Paid API calls are LOCKED by tender. Middle-click Waybar or click Unlock API to allow `tender gen`.",
                &["banner"],
            ));
        }
        if wallet.exhausted_402 {
            self.content.append(&wrapped(
                "Gemini API Prepay balance hit $0 (HTTP 402). Add credits in AI Studio, then click +$25 or run `tender topup`.",
                &["banner", "stop"],
            ));
        } else if wallet.is_critical(cfg) {
            self.content.append(&wrapped(
                &format!(
                    "Gemini API Prepay is {:.0}% saturated (${:.2} left). tender stops paid calls at the deposit.",
                    wallet.saturation_pct, wallet.remaining_usd
                ),
                &["banner", "stop"],
            ));
        } else if wallet.api_active {
            self.content.append(&wrapped(
                &format!(
                    "Paid Gemini API active ({}): ${:.2} of ${:.2} Prepay spent.",
                    cfg.default_model, wallet.spent_usd, wallet.deposit_usd
                ),
                &["banner", "caution"],
            ));
        }
        if let Some(line) = batch_line(wallet) {
            self.content.append(&wrapped(&line, &["small", "dim"]));
        }
    }

    fn render_overview(self: &Rc<Self>, snap: &Snapshot, cfg: &Config, now: chrono::DateTime<Utc>) {
        let (agy, wallet) = (&snap.agy, &snap.wallet);
        self.render_banners(snap, cfg);
        if !snap.credits.is_empty() {
            self.content
                .append(&label("IMAGES · NANO BANANA", &["section"]));
        }

        // Card 1: Antigravity 5h included bucket
        let agy_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        agy_card.add_css_class("tile");

        let agy_top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let agy_title = label("Antigravity 5h (NB2 included)", &["meter-title"]);
        agy_title.set_hexpand(true);
        let agy_val_str = if agy.on_cooldown {
            format!("0 / ~{} left", agy.estimated_cap)
        } else {
            format!("~{} / ~{} left", agy.remaining, agy.estimated_cap)
        };
        let agy_color = if agy.on_cooldown {
            "caution"
        } else if agy.used == 0 {
            "dim"
        } else if agy.is_low(cfg.low_threshold_pct) {
            "caution"
        } else {
            "frost"
        };
        let agy_val = label(&agy_val_str, &["meter-val", agy_color]);
        agy_top.append(&agy_title);
        agy_top.append(&agy_val);
        agy_card.append(&agy_top);

        let agy_bar = gtk::ProgressBar::new();
        let agy_frac = if agy.on_cooldown || agy.estimated_cap == 0 {
            0.0
        } else {
            (agy.remaining as f64 / agy.estimated_cap as f64).clamp(0.0, 1.0)
        };
        agy_bar.set_fraction(agy_frac);
        if agy_color == "caution" {
            agy_bar.add_css_class("caution");
        } else if agy_color == "dim" {
            agy_bar.add_css_class("idle");
        }
        agy_card.append(&agy_bar);

        let agy_sub = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let agy_left_s = if agy.on_cooldown {
            format!("{} used · 429 QUOTA_EXHAUSTED", agy.used)
        } else if let Some(ws) = agy.window_start {
            format!("{} used since {}", agy.used, format_local_hhmm(ws))
        } else {
            "0 used in current 5h window".to_string()
        };
        let agy_right_s = match (agy.on_cooldown, agy.reset_at) {
            (true, Some(r)) => {
                format!(
                    "Resets {} ({})",
                    format_local_hhmm(r),
                    format_duration_hm((r - now).num_seconds())
                )
            }
            (false, Some(r)) => {
                format!(
                    "Rolls {} ({})",
                    format_local_hhmm(r),
                    format_duration_hm((r - now).num_seconds())
                )
            }
            _ => "Starts on next gen".to_string(),
        };
        let l_sub = label(&agy_left_s, &["small", "dim"]);
        l_sub.set_hexpand(true);
        let r_sub = label(&agy_right_s, &["small", "dim"]);
        agy_sub.append(&l_sub);
        agy_sub.append(&r_sub);
        agy_card.append(&agy_sub);
        self.content.append(&agy_card);

        // Card 2: Gemini API Prepay Saturation
        let api_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        api_card.add_css_class("tile");

        let spec = resolve_model(&cfg.default_model).ok();
        let short_m = spec.map(|m| m.short_name).unwrap_or("API");

        let api_top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let api_title = label(&format!("Gemini API Prepay ({short_m})"), &["meter-title"]);
        api_title.set_hexpand(true);
        let api_color = if wallet.is_critical(cfg) {
            "stop"
        } else if wallet.api_active {
            "caution"
        } else {
            "frost"
        };
        let api_val = label(
            &format!("${:.2} / ${:.0}", wallet.spent_usd, wallet.deposit_usd),
            &["meter-val", api_color],
        );
        api_top.append(&api_title);
        api_top.append(&api_val);
        api_card.append(&api_top);

        let api_bar = gtk::ProgressBar::new();
        api_bar.set_fraction((wallet.saturation_pct / 100.0).clamp(0.0, 1.0));
        api_bar.add_css_class(api_color);
        api_card.append(&api_bar);

        let est_std = spec
            .map(|m| (wallet.remaining_usd / m.est_1k_std_usd).floor() as u64)
            .unwrap_or(0);
        let est_batch = spec
            .map(|m| (wallet.remaining_usd / m.est_1k_batch_usd).floor() as u64)
            .unwrap_or(0);
        let api_sub = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let api_l = label(
            &format!(
                "{:.0}% used (${:.2} left)",
                wallet.saturation_pct, wallet.remaining_usd
            ),
            &["small", "dim"],
        );
        api_l.set_hexpand(true);
        let api_r = label(
            &format!("~{est_std} std / ~{est_batch} batch"),
            &["small", "dim"],
        );
        api_sub.append(&api_l);
        api_sub.append(&api_r);
        api_card.append(&api_sub);
        self.content.append(&api_card);
        self.render_credit_cards(snap, now);
    }

    fn render_credit_cards(self: &Rc<Self>, snap: &Snapshot, now: chrono::DateTime<Utc>) {
        let on_open = self.open_detail_fn();
        let mut group = String::new();
        for v in &snap.credits {
            if v.group != group {
                group = v.group.clone();
                let title = match group.as_str() {
                    "3d" => "3D MODELS".to_string(),
                    g => g.to_uppercase(),
                };
                self.content.append(&label(&title, &["section"]));
            }
            self.content
                .append(&credits_ui::service_card(v, now, &on_open));
        }
    }

    fn render_detail(
        self: &Rc<Self>,
        v: &tender_core::credits::ServiceView,
        now: chrono::DateTime<Utc>,
    ) {
        let w = Rc::downgrade(self);
        let back: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(d) = w.upgrade() {
                d.later(|d| d.close_detail());
            }
        });
        let w = Rc::downgrade(self);
        let read: Rc<dyn Fn(&str)> = Rc::new(move |key: &str| {
            if let Some(d) = w.upgrade() {
                d.send_cli(["credits".to_string(), "read".into(), key.to_string()]);
            }
        });
        let w = Rc::downgrade(self);
        let open: Rc<dyn Fn(&str)> = Rc::new(move |key: &str| {
            if let Some(d) = w.upgrade() {
                d.send_cli(["credits".to_string(), "open".into(), key.to_string()]);
            }
        });
        for widget in credits_ui::detail(v, now, &DetailActions { back, read, open }) {
            self.content.append(&widget);
        }
    }

    fn render_ledger(self: &Rc<Self>, snap: &Snapshot, now: chrono::DateTime<Utc>) {
        let wallet = &snap.wallet;
        let filter = self.filter.borrow().clone();

        if !snap.credits.is_empty() {
            let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let mut options: Vec<(Option<String>, String)> = vec![
                (None, "All".into()),
                (Some("nb".into()), "Nano Banana".into()),
            ];
            options.extend(
                snap.credits
                    .iter()
                    .map(|v| (Some(v.key.clone()), v.name.clone())),
            );
            for (id, text) in options {
                let b = gtk::Button::with_label(&text);
                b.add_css_class("flat-chip");
                b.set_focus_on_click(false);
                if id == filter {
                    b.add_css_class("active");
                }
                let w = Rc::downgrade(self);
                b.connect_clicked(move |_| {
                    if let Some(d) = w.upgrade() {
                        let id = id.clone();
                        d.later(move |d| {
                            d.filter.replace(id);
                            d.render();
                        });
                    }
                });
                chips.append(&b);
            }
            self.content.append(&chips);
        }

        let sum = gtk::Box::new(gtk::Orientation::Vertical, 4);
        sum.add_css_class("tile");
        if snap.credits.is_empty() {
            sum.append(&label("CYCLE SUMMARY", &["section"]));
            sum.append(&label(
                &format!(
                    "Today: ${:.4} ({} calls) · Cycle: ${:.4} / ${:.2} ({} calls)",
                    wallet.today_spent_usd,
                    wallet.today_calls,
                    wallet.spent_usd,
                    wallet.deposit_usd,
                    wallet.calls_in_cycle
                ),
                &["small"],
            ));
        } else {
            sum.append(&label(
                "THIS CYCLE, IN EACH SERVICE'S OWN UNIT",
                &["section"],
            ));
            let grid = gtk::Grid::new();
            grid.set_column_spacing(8);
            grid.set_row_spacing(5);
            let mut rows = vec![(
                "NB".to_string(),
                format!("Prepay, {} calls", wallet.calls_in_cycle),
                format!("${:.2}", wallet.spent_usd),
            )];
            for v in &snap.credits {
                let (since, used) = credits_ui::cycle_use(v);
                rows.push((v.abbr(), since, used));
            }
            for (i, (abbr, what, amount)) in rows.into_iter().enumerate() {
                let row = i as i32;
                grid.attach(&label(&abbr, &["abbr"]), 0, row, 1, 1);
                let w = label(&what, &["small"]);
                w.set_hexpand(true);
                grid.attach(&w, 1, row, 1, 1);
                grid.attach(&label(&amount, &["meter-val"]), 2, row, 1, 1);
            }
            sum.append(&grid);
        }
        self.content.append(&sum);

        enum Row<'a> {
            Prepay(&'a LedgerEntry),
            Spend(&'a tender_core::credits::Spend),
        }
        let show_nb = filter.as_deref().is_none_or(|f| f == "nb");
        let mut rows: Vec<(chrono::DateTime<Utc>, Row)> = Vec::new();
        if show_nb {
            rows.extend(wallet.recent.iter().map(|e| (e.ts, Row::Prepay(e))));
        }
        rows.extend(
            snap.spends
                .iter()
                .filter(|s| filter.as_deref().is_none_or(|f| f == s.service))
                .map(|s| (s.ts, Row::Spend(s))),
        );
        rows.sort_by_key(|r| std::cmp::Reverse(r.0));

        if rows.is_empty() {
            let empty = gtk::Box::new(gtk::Orientation::Vertical, 4);
            empty.add_css_class("tile");
            empty.append(&wrapped(
                if snap.credits.is_empty() {
                    "No Gemini API calls recorded in this cycle yet. Use `tender gen` when Antigravity is on reset."
                } else {
                    "Nothing recorded yet. Paid image calls land here, and credits spent elsewhere once someone runs `tender credits spend`."
                },
                &["small", "dim"],
            ));
            self.content.append(&empty);
            return;
        }

        let mut day = String::new();
        let mut list = gtk::Box::new(gtk::Orientation::Vertical, 5);
        for (ts, row) in rows.into_iter().take(LEDGER_ROWS) {
            let d = credits_ui::day_label(ts, now);
            if d != day {
                if list.first_child().is_some() {
                    self.content.append(&list);
                    list = gtk::Box::new(gtk::Orientation::Vertical, 5);
                }
                self.content.append(&label(&d, &["section"]));
                day = d;
            }
            match row {
                Row::Prepay(e) => list.append(&prepay_row(e)),
                Row::Spend(s) => {
                    let abbr = snap
                        .credits
                        .iter()
                        .find(|v| v.key == s.service)
                        .map(|v| v.abbr())
                        .unwrap_or_else(|| {
                            s.service.chars().take(2).collect::<String>().to_uppercase()
                        });
                    list.append(&credits_ui::spend_row(s, &abbr));
                }
            }
        }
        self.content.append(&list);
        if !snap.credits.is_empty() {
            self.content.append(&wrapped(
                "Credit rows are written by whoever spent them, with `tender credits spend`.",
                &["small", "dim"],
            ));
        }
    }

    /// Headless screenshot capture (`GDK_BACKEND=broadway`) for docs & visual tests.
    pub fn shoot(
        self: &Rc<Self>,
        out: String,
        tab: Tab,
        detail: Option<String>,
        app: gtk::Application,
    ) {
        self.tab.set(tab);
        self.detail.replace(detail);
        self.open(None);
        self.d
            .shoot(PathBuf::from(out), Duration::from_millis(800), app);
    }
}

/// The shared state color for a lamp class (`Lamp::class`), by what it means.
fn status_of(class: &str) -> Status {
    match class {
        "ok" => Status::Frost,
        "credits-ready" => Status::Go,
        "low" | "cooldown" | "credits-wait" | "api-active" => Status::Caution,
        "error" | "api-critical" | "credits-out" => Status::Stop,
        "locked" => Status::Violet,
        _ => Status::Idle,
    }
}

/// One paid Gemini call as a ledger row.
fn prepay_row(e: &LedgerEntry) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("ledger-row");
    row.add_css_class("well");
    let tag_l = label("NB", &["abbr"]);
    tag_l.set_valign(gtk::Align::Center);
    row.append(&tag_l);

    let model_short = resolve_model(&e.model)
        .map(|m| m.short_name)
        .unwrap_or(e.model.as_str());
    let when = e.ts.with_timezone(&Local).format("%H:%M");
    let tag = e.tag.as_deref().unwrap_or(&e.image_size);

    let left = label(&format!("{when} · {model_short} · {tag}"), &["small"]);
    left.set_ellipsize(gtk::pango::EllipsizeMode::End);
    left.set_hexpand(true);

    let about = if e.estimated { "~" } else { "" };
    let right_txt = match (e.http_status, &e.error) {
        (200, None) => format!("{about}${:.4}", e.cost_usd),
        (200, Some(_)) => format!("no image · {about}${:.4}", e.cost_usd),
        (0, _) => format!("no answer · {about}${:.4}", e.cost_usd),
        (code, _) => format!("HTTP {code}"),
    };
    let right_cls = if e.http_status == 200 && e.error.is_none() {
        "frost"
    } else {
        "stop"
    };
    let right = label(&right_txt, &["meter-val", right_cls]);

    row.append(&left);
    row.append(&right);
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stylesheet_uses_only_palette_tokens() {
        let names: Vec<&str> = bar_anchor::palette::TOKENS
            .iter()
            .map(|(n, _)| *n)
            .collect();
        let rules: String = APP_CSS
            .split("/*")
            .map(|part| part.split_once("*/").map_or(part, |(_, after)| after))
            .collect();
        for word in rules.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '@')) {
            if let Some(color) = word.strip_prefix('@') {
                let token = color.strip_prefix("ba_");
                assert!(
                    token.is_some_and(|t| names.contains(&t)),
                    "@{color} is not a bar-anchor token"
                );
            }
        }
        assert!(!APP_CSS.contains("@define-color"));
    }

    #[test]
    fn every_lamp_state_has_a_color_by_meaning() {
        assert_eq!(status_of(Level::Ok.class()), Status::Frost);
        assert_eq!(status_of(Level::Ready.class()), Status::Go);
        assert_eq!(status_of(Level::ApiActive.class()), Status::Caution);
        assert_eq!(status_of(Level::CreditsOut.class()), Status::Stop);
        assert_eq!(status_of(Level::Idle.class()), Status::Idle);
        for level in Level::ALL {
            let idle = matches!(level, Level::Idle | Level::Spent);
            assert_eq!(status_of(level.class()) == Status::Idle, idle, "{level:?}");
        }
    }
}
