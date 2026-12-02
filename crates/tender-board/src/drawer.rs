//! GTK4 Layer-Shell drawer UI for `tender`: Overview and Ledger.

use crate::anim::{Motion, Spring};
use crate::linux::{find_monitor, load_config};
use crate::stage::Stage;
use async_channel::Sender;
use bar_anchor::Anchor;
use bar_anchor::outside::Outside;
use chrono::{Local, Utc};
use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{Edge as LsEdge, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tender_core::antigravity::{AntigravityStatus, TranscriptScanner};
use tender_core::config::Config;
use tender_core::lamp::{Lamp, SPARK, format_duration_hm, format_local_hhmm};
use tender_core::ledger::{
    State, WalletSummary, count_active_markers, load_ledger, summarize_wallet,
};
use tender_core::models::resolve_model;
use tender_core::paths;

const DRAWER_MAX_HEIGHT: f64 = 0.80;
const DRAWER_GAP: f64 = 8.0;

pub enum Msg {
    OtherDrawerOpened,
    Control { cmd: String, anchor: Option<Anchor> },
    Refresh,
    Tick,
    Restyle,
    Notice(String, bool),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Overview,
    Ledger,
}

impl Tab {
    const ALL: [Tab; 2] = [Tab::Overview, Tab::Ledger];
    fn label(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Ledger => "Ledger",
        }
    }
}

pub struct Drawer {
    pub window: gtk::ApplicationWindow,
    /// Closes the drawer on an outside press, which still lands. Only a
    /// layer surface has one.
    outside: Option<Rc<Outside>>,
    tx: Sender<Msg>,
    stage: Stage,
    spring: Spring,
    visible: Cell<bool>,
    cfg: RefCell<Config>,
    scanner: RefCell<TranscriptScanner>,
    tab: Cell<Tab>,
    tabs: Vec<(Tab, gtk::Button)>,
    lamp: gtk::Label,
    sub: gtk::Label,
    chip: gtk::Label,
    notice: gtk::Label,
    content: gtk::Box,
    notice_timer: RefCell<Option<glib::SourceId>>,
    shooting: Cell<bool>,
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    for c in classes {
        l.add_css_class(c);
    }
    l
}

fn wrapped(text: &str, classes: &[&str]) -> gtk::Label {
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

impl Drawer {
    pub fn new(app: &gtk::Application, tx: Sender<Msg>, layer: bool) -> Rc<Self> {
        let cfg = load_config();
        let window = gtk::ApplicationWindow::new(app);
        window.add_css_class("tender");
        window.set_decorated(false);
        window.set_title(Some("Tender"));
        if layer {
            window.init_layer_shell();
            window.set_layer(Layer::Overlay);
            window.set_namespace(Some("tender"));
            for e in [LsEdge::Top, LsEdge::Bottom, LsEdge::Left, LsEdge::Right] {
                window.set_anchor(e, true);
            }
            window.set_exclusive_zone(0);
        }

        let lamp = label(SPARK, &["lamp"]);
        lamp.set_valign(gtk::Align::Center);
        let brand = label("TENDER", &["brand"]);
        let sub = label("Nano Banana fuel & API", &["sub"]);
        sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let who = gtk::Box::new(gtk::Orientation::Vertical, 0);
        who.set_hexpand(true);
        who.append(&brand);
        who.append(&sub);
        let chip = label("IDLE", &["chip"]);
        chip.set_valign(gtk::Align::Center);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 10);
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
        scroll.set_child(Some(&content));

        let foot = label(
            "1-2 tabs · l lock API · b billing · r refresh · Esc",
            &["foot"],
        );

        let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
        panel.add_css_class("panel");
        panel.append(&header);
        panel.append(&notice);
        panel.append(&tabrow);
        panel.append(&scroll);
        panel.append(&foot);

        let width = cfg.bar.drawer_width.max(368) as f64;
        let spring = Spring::new(&panel, Motion::PANEL);
        let stage = Stage::new(&spring, width, DRAWER_MAX_HEIGHT, DRAWER_GAP);
        window.set_child(Some(&stage));

        let outside = layer.then(|| Outside::new(&window, "tender"));
        let d = Rc::new(Self {
            window,
            outside,
            tx,
            stage,
            spring,
            visible: Cell::new(false),
            cfg: RefCell::new(cfg),
            scanner: RefCell::new(TranscriptScanner::default()),
            tab: Cell::new(Tab::Overview),
            tabs,
            lamp,
            sub,
            chip,
            notice,
            content,
            notice_timer: RefCell::new(None),
            shooting: Cell::new(false),
        });
        d.connect();
        d
    }

    fn connect(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        self.stage.connect_outside(move || {
            if let Some(d) = w.upgrade() {
                d.hide();
            }
        });
        if let Some(outside) = &self.outside {
            let w = Rc::downgrade(self);
            outside.connect(move || {
                if let Some(d) = w.upgrade() {
                    d.hide();
                }
            });
        }
        let w = Rc::downgrade(self);
        self.stage.connect_placed(move |(x, y)| {
            if let Some(d) = w.upgrade() {
                d.spring.set_origin(x, y);
                if let Some(o) = &d.outside {
                    o.placed(d.stage.rect());
                }
            }
        });

        for (tab, b) in &self.tabs {
            let w = Rc::downgrade(self);
            let tab = *tab;
            b.connect_clicked(move |_| {
                if let Some(d) = w.upgrade() {
                    d.set_tab(tab);
                }
            });
        }

        let keys = gtk::EventControllerKey::new();
        let w = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(d) = w.upgrade() else {
                return glib::Propagation::Proceed;
            };
            d.on_key(key)
        });
        self.window.add_controller(keys);
    }

    fn on_key(self: &Rc<Self>, key: gdk::Key) -> glib::Propagation {
        match key {
            gdk::Key::Escape => self.hide(),
            gdk::Key::_1 => self.set_tab(Tab::Overview),
            gdk::Key::_2 => self.set_tab(Tab::Ledger),
            gdk::Key::l => self.send_cli(["lock-toggle"]),
            gdk::Key::b => self.send_cli(["open-billing"]),
            gdk::Key::r => self.render(),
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
            Msg::OtherDrawerOpened => self.hide(),
            Msg::Control { cmd, anchor } => match cmd.as_str() {
                "toggle" => {
                    if self.visible.get() {
                        self.hide();
                    } else if !self.swallow_toggle() {
                        self.open(anchor);
                    }
                }
                "show" => self.open(anchor),
                "hide" => self.hide(),
                _ => self.open(anchor),
            },
            Msg::Refresh => {
                *self.cfg.borrow_mut() = load_config();
                if self.visible.get() {
                    self.render();
                }
            }
            Msg::Tick => {
                if self.visible.get() && !self.shooting.get() {
                    self.render();
                }
            }
            Msg::Restyle => {
                let cfg = load_config();
                crate::theme::apply(&cfg);
                *self.cfg.borrow_mut() = cfg;
                if self.visible.get() {
                    self.render();
                }
            }
            Msg::Notice(text, is_bad) => self.show_notice(&text, is_bad),
        }
    }

    fn show_notice(&self, text: &str, is_bad: bool) {
        if let Some(src) = self.notice_timer.borrow_mut().take() {
            src.remove();
        }
        self.notice.set_text(text);
        if is_bad {
            self.notice.add_css_class("bad");
        } else {
            self.notice.remove_css_class("bad");
        }
        self.notice.set_visible(!text.is_empty());
        let n = self.notice.clone();
        let id = glib::timeout_add_local_once(Duration::from_secs(4), move || {
            n.set_visible(false);
        });
        *self.notice_timer.borrow_mut() = Some(id);
    }

    fn open(self: &Rc<Self>, anchor: Option<Anchor>) {
        if let Some(o) = &self.outside {
            o.opened();
        }
        if let Some(name) = anchor.as_ref().and_then(|a| a.monitor.clone())
            && let Some(m) = find_monitor(&name)
        {
            self.window.set_monitor(Some(&m));
        }
        self.stage.set_anchor(anchor);
        let was_visible = self.visible.replace(true);
        self.render();
        self.window.set_visible(true);
        self.window.present();
        if !was_visible && !self.shooting.get() {
            bar_anchor::drawers::opened("tender");
            self.spring.play_in(0);
        }
    }

    /// Whether a toggle is the rest of the click on the bar icon that closed
    /// the drawer.
    fn swallow_toggle(&self) -> bool {
        self.outside.as_ref().is_some_and(|o| o.swallow_toggle())
    }

    fn hide(self: &Rc<Self>) {
        if !self.visible.replace(false) {
            return;
        }
        if let Some(o) = &self.outside {
            o.closing();
        }
        let w = Rc::downgrade(self);
        self.spring.play_out(move || {
            if let Some(d) = w.upgrade()
                && !d.visible.get()
            {
                d.window.set_visible(false);
            }
        });
    }

    fn set_tab(self: &Rc<Self>, tab: Tab) {
        if tab != self.tab.get() {
            self.tab.set(tab);
            self.render();
        }
    }

    fn clear_content(&self) {
        while let Some(child) = self.content.first_child() {
            self.content.remove(&child);
        }
    }

    fn update_header(&self, agy: &AntigravityStatus, wallet: &WalletSummary, cfg: &Config) {
        let now = Utc::now();
        let lamp = Lamp::build(agy, wallet, cfg, now);
        for cls in [
            "idle",
            "ok",
            "low",
            "cooldown",
            "locked",
            "api-active",
            "api-critical",
        ] {
            self.lamp.remove_css_class(cls);
            self.chip.remove_css_class(cls);
        }
        self.lamp.add_css_class(&lamp.class);
        self.chip.add_css_class(&lamp.class);

        let chip_txt = match lamp.class.as_str() {
            "api-critical" => "API CAP WARNING",
            "api-active" => "PAID API ACTIVE",
            "locked" => "API LOCKED",
            "cooldown" => "ON RESET",
            "low" => "LOW QUOTA",
            "ok" => "INCLUDED 5H",
            _ => "IDLE",
        };
        self.chip.set_text(chip_txt);
        self.sub.set_text(&format!(
            "NB2 included + {} Prepay",
            resolve_model(&cfg.default_model)
                .map(|m| m.short_name)
                .unwrap_or("API")
        ));
    }

    pub fn render(self: &Rc<Self>) {
        let cfg = self.cfg.borrow().clone();
        let now = Utc::now();
        let brains = paths::discover_antigravity_brain_dirs(&cfg.antigravity_brain_dirs);
        let agy = self.scanner.borrow_mut().scan(
            &brains,
            now,
            cfg.antigravity_window_hours,
            cfg.antigravity_estimated_cap,
        );
        let state = State::load(&paths::state_file(), &cfg).unwrap_or_default();
        let entries = load_ledger(&paths::ledger_file()).unwrap_or_default();
        let active = count_active_markers(&paths::active_dir())
            + tender_core::batch::count_pending_batches(&paths::batches_dir());
        let wallet = summarize_wallet(&state, &entries, &cfg, now, active);

        self.update_header(&agy, &wallet, &cfg);
        let cur_tab = self.tab.get();
        for (t, b) in &self.tabs {
            if *t == cur_tab {
                b.add_css_class("active");
            } else {
                b.remove_css_class("active");
            }
        }

        self.clear_content();
        match cur_tab {
            Tab::Overview => self.render_overview(&agy, &wallet, &cfg, now),
            Tab::Ledger => self.render_ledger(&wallet),
        }
    }

    fn render_overview(
        self: &Rc<Self>,
        agy: &AntigravityStatus,
        wallet: &WalletSummary,
        cfg: &Config,
        now: chrono::DateTime<Utc>,
    ) {
        if wallet.exhausted_402 || wallet.saturation_pct >= cfg.api_warn_pct as f64 {
            let msg = if wallet.exhausted_402 {
                "Gemini API Prepay balance hit $0 (HTTP 402). Add credits in AI Studio, then click +$25 or run `tender topup`."
                    .to_string()
            } else {
                format!(
                    "Gemini API Prepay is {:.0}% saturated (${:.2} left). Requests stop with HTTP 402 at $0.",
                    wallet.saturation_pct, wallet.remaining_usd
                )
            };
            let b = wrapped(&msg, &["banner", "red"]);
            self.content.append(&b);
        } else if wallet.api_active {
            let msg = format!(
                "Paid Gemini API active ({}): spending Prepay balance (${:.2} / ${:.2}).",
                cfg.default_model, wallet.spent_usd, wallet.deposit_usd
            );
            self.content.append(&wrapped(&msg, &["banner", "orange"]));
        } else if wallet.api_locked {
            self.content.append(&wrapped(
                "Paid API calls are LOCKED by tender. Middle-click Waybar or click Unlock API to allow `tender gen`.",
                &["banner"],
            ));
        }

        // Card 1: Antigravity 5h included bucket
        let agy_card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        agy_card.add_css_class("card");

        let agy_top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let agy_title = label("Antigravity 5h (NB2 included)", &["meter-title"]);
        agy_title.set_hexpand(true);
        let agy_val_str = if agy.on_cooldown {
            format!("0 / ~{} left", agy.estimated_cap)
        } else {
            format!("~{} / ~{} left", agy.remaining, agy.estimated_cap)
        };
        let agy_color = if agy.on_cooldown {
            "yellow"
        } else if agy.used > 0 {
            let pct_left = (agy.remaining as f64 / agy.estimated_cap.max(1) as f64) * 100.0;
            if pct_left < cfg.low_threshold_pct as f64 {
                "yellow"
            } else {
                "frost"
            }
        } else {
            "dim"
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
        if agy_color == "yellow" {
            agy_bar.add_css_class("yellow");
        } else if agy_color == "dim" {
            agy_bar.add_css_class("dim");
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
        api_card.add_css_class("card");

        let spec = resolve_model(&cfg.default_model).ok();
        let short_m = spec.map(|m| m.short_name).unwrap_or("API");

        let api_top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let api_title = label(&format!("Gemini API Prepay ({short_m})"), &["meter-title"]);
        api_title.set_hexpand(true);
        let api_color = if wallet.exhausted_402 || wallet.saturation_pct >= cfg.api_warn_pct as f64
        {
            "red"
        } else if wallet.api_active {
            "orange"
        } else {
            "blue"
        };
        let api_val = label(
            &format!("${:.2} / ${:.0}", wallet.spent_usd, wallet.deposit_usd),
            &[
                "meter-val",
                if api_color == "blue" {
                    "frost"
                } else {
                    api_color
                },
            ],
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

        // Action row
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_homogeneous(true);

        let b_lock = gtk::Button::with_label(if wallet.api_locked {
            "Unlock API"
        } else {
            "Lock API"
        });
        b_lock.add_css_class("action");
        if wallet.api_locked {
            b_lock.add_css_class("locked");
        } else if wallet.api_active {
            b_lock.add_css_class("warn");
        }
        b_lock.set_focus_on_click(false);
        let w = Rc::downgrade(self);
        b_lock.connect_clicked(move |_| {
            if let Some(d) = w.upgrade() {
                d.send_cli(["lock-toggle"]);
            }
        });

        let b_topup = gtk::Button::with_label("+$25");
        b_topup.add_css_class("action");
        b_topup.set_focus_on_click(false);
        let w = Rc::downgrade(self);
        b_topup.connect_clicked(move |_| {
            if let Some(d) = w.upgrade() {
                d.send_cli(["topup", "25"]);
            }
        });

        let b_bill = gtk::Button::with_label("Billing");
        b_bill.add_css_class("action");
        b_bill.set_focus_on_click(false);
        let w = Rc::downgrade(self);
        b_bill.connect_clicked(move |_| {
            if let Some(d) = w.upgrade() {
                d.send_cli(["open-billing"]);
            }
        });

        let b_ref = gtk::Button::with_label("Refresh");
        b_ref.add_css_class("action");
        b_ref.set_focus_on_click(false);
        let w = Rc::downgrade(self);
        b_ref.connect_clicked(move |_| {
            if let Some(d) = w.upgrade() {
                d.render();
            }
        });

        actions.append(&b_lock);
        actions.append(&b_topup);
        actions.append(&b_bill);
        actions.append(&b_ref);
        self.content.append(&actions);
    }

    fn render_ledger(self: &Rc<Self>, wallet: &WalletSummary) {
        let sum = gtk::Box::new(gtk::Orientation::Vertical, 4);
        sum.add_css_class("card");
        sum.append(&label("CYCLE SUMMARY", &["section-label"]));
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
        self.content.append(&sum);

        self.content.append(&label(
            &format!("RECENT API CALLS ({})", wallet.recent.len()),
            &["section-label"],
        ));

        if wallet.recent.is_empty() {
            let empty = gtk::Box::new(gtk::Orientation::Vertical, 4);
            empty.add_css_class("card");
            empty.append(&wrapped(
                "No Gemini API calls recorded in this cycle yet. Use `tender gen` when Antigravity is on reset.",
                &["small", "dim"],
            ));
            self.content.append(&empty);
            return;
        }

        let list = gtk::Box::new(gtk::Orientation::Vertical, 5);
        for e in wallet.recent.iter().take(12) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("ledger-row");

            let model_short = resolve_model(&e.model)
                .map(|m| m.short_name)
                .unwrap_or(e.model.as_str());
            let when = e.ts.with_timezone(&Local).format("%m-%d %H:%M");
            let tag = e.tag.as_deref().unwrap_or(&e.image_size);

            let left = label(&format!("{when} · {model_short} · {tag}"), &["small"]);
            left.set_ellipsize(gtk::pango::EllipsizeMode::End);
            left.set_hexpand(true);

            let right_txt = if e.http_status == 200 {
                format!("${:.4}", e.cost_usd)
            } else {
                format!("HTTP {}", e.http_status)
            };
            let right_cls = if e.http_status == 200 { "frost" } else { "red" };
            let right = label(&right_txt, &["meter-val", right_cls]);

            row.append(&left);
            row.append(&right);
            list.append(&row);
        }
        self.content.append(&list);
    }

    /// Headless screenshot capture (`GDK_BACKEND=broadway`) for docs & visual tests.
    pub fn shoot(self: &Rc<Self>, out: String, tab: Tab, app: gtk::Application) {
        self.shooting.set(true);
        self.tab.set(tab);
        let width = self.cfg.borrow().bar.drawer_width.max(368) + 48;
        self.window.set_default_size(width, 720);
        self.open(None);
        let d = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(800), move || {
            d.spring.settle();
            let tries = Rc::new(Cell::new(0));
            glib::timeout_add_local(Duration::from_millis(100), move || {
                let widget: gtk::Widget = d.spring.clone().upcast();
                let (wd, ht) = (widget.width(), widget.height());
                tries.set(tries.get() + 1);
                if wd > 0 && ht > 0 {
                    let paintable = gtk::WidgetPaintable::new(Some(&widget));
                    let snapshot = gtk::Snapshot::new();
                    paintable.snapshot(&snapshot, wd as f64, ht as f64);
                    if let (Some(node), Some(renderer)) = (
                        snapshot.to_node(),
                        widget.native().and_then(|n| n.renderer()),
                    ) {
                        let tex = renderer.render_texture(&node, None);
                        match tex.save_to_png(&out) {
                            Ok(()) => println!("{out} {wd}x{ht}"),
                            Err(e) => eprintln!("tender-board: {e}"),
                        }
                        app.quit();
                        return glib::ControlFlow::Break;
                    }
                }
                if tries.get() < 50 {
                    glib::ControlFlow::Continue
                } else {
                    eprintln!("tender-board: nothing to draw ({wd}x{ht})");
                    app.quit();
                    glib::ControlFlow::Break
                }
            });
        });
    }
}
