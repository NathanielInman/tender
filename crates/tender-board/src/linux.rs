//! Linux event loop, IPC socket, compositor drawer coordination, and config/state file watches.

use crate::drawer::{Drawer, Msg, Tab};
use anyhow::Context;
use async_channel::Sender;
use bar_anchor::{Anchor, drawers};
use gtk::gio;
use gtk::prelude::*;
use serde::Deserialize;
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use tender_core::config::Config;
use tender_core::paths::Paths;
use tender_core::store::FileLock;
use tender_core::waybar;

#[derive(Deserialize)]
struct ControlMsg {
    cmd: String,
    #[serde(default)]
    anchor: Option<Anchor>,
}

struct CliOpts {
    anchor: Option<Anchor>,
    shot_out: Option<String>,
    shot_tab: Option<String>,
}

fn parse_args() -> Result<CliOpts, i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut opts = CliOpts {
        anchor: None,
        shot_out: None,
        shot_tab: None,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-V" | "--version" => {
                println!("tender-board {}", env!("CARGO_PKG_VERSION"));
                return Err(0);
            }
            "-h" | "--help" => {
                println!(
                    "tender-board [--anchor <json>] [--shot <out.png> [overview|resets|ledger|<service>]]"
                );
                return Err(0);
            }
            "--anchor" => {
                i += 1;
                if let Some(raw) = args.get(i) {
                    opts.anchor = serde_json::from_str(raw).ok();
                }
            }
            "--shot" => {
                i += 1;
                opts.shot_out = Some(
                    args.get(i)
                        .cloned()
                        .unwrap_or_else(|| "tender-board.png".into()),
                );
                if let Some(next) = args.get(i + 1)
                    && !next.starts_with('-')
                {
                    i += 1;
                    opts.shot_tab = Some(next.clone());
                }
            }
            other => {
                eprintln!("tender-board: unknown flag `{other}`");
                return Err(1);
            }
        }
        i += 1;
    }
    Ok(opts)
}

/// Take the single-instance lock and the control socket. `None` when another board holds them.
fn claim(paths: &Paths) -> anyhow::Result<Option<(FileLock, UnixListener)>> {
    let Some(lock) = FileLock::try_exclusive(&paths.board_lock())? else {
        return Ok(None);
    };
    // Ours now, so a socket left here belongs to a board that died.
    let sock = paths.board_socket();
    let _ = std::fs::remove_file(&sock);
    let listener =
        UnixListener::bind(&sock).with_context(|| format!("binding {}", sock.display()))?;
    Ok(Some((lock, listener)))
}

fn serve(listener: UnixListener, tx: Sender<Msg>) {
    for stream in listener.incoming().flatten() {
        handle_client(stream, &tx);
    }
}

fn handle_client(mut stream: UnixStream, tx: &Sender<Msg>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut line = String::new();
    let Ok(n) = BufReader::new(&stream).read_line(&mut line) else {
        return;
    };
    if n == 0 {
        return;
    }
    if let Ok(msg) = serde_json::from_str::<ControlMsg>(line.trim()) {
        let m = match msg.cmd.as_str() {
            "refresh" => Msg::Refresh,
            cmd => Msg::Control {
                cmd: cmd.to_string(),
                anchor: msg.anchor,
            },
        };
        let _ = tx.send_blocking(m);
        let _ = writeln!(stream, "{{\"ok\":true}}");
    } else {
        let _ = writeln!(
            stream,
            "{{\"ok\":false,\"error\":\"invalid control json\"}}"
        );
    }
}

fn file_mtime(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn start_watches(paths: &Paths, tx: Sender<Msg>) {
    let watch_paths: Vec<(PathBuf, bool)> = vec![
        (paths.state_file(), false),
        (paths.ledger_file(), false),
        (paths.credits_file(), false),
        (paths.credits_ledger_file(), false),
        (paths.active_dir(), false),
        (paths.batches_dir(), false),
        (paths.config_file(), true),
        (paths.style_file(), true),
        (waybar::style_path(), true),
    ];
    std::thread::spawn(move || {
        let mut prev: Vec<Option<SystemTime>> =
            watch_paths.iter().map(|(p, _)| file_mtime(p)).collect();
        loop {
            std::thread::sleep(Duration::from_millis(400));
            let mut need_refresh = false;
            let mut need_restyle = false;
            for (idx, (path, restyle)) in watch_paths.iter().enumerate() {
                let now = file_mtime(path);
                if now != prev[idx] {
                    prev[idx] = now;
                    need_refresh = true;
                    if *restyle {
                        need_restyle = true;
                    }
                }
            }
            if need_restyle {
                let _ = tx.send_blocking(Msg::Restyle);
            } else if need_refresh {
                let _ = tx.send_blocking(Msg::Refresh);
            }
        }
    });
}

pub fn find_monitor(connector: &str) -> Option<gtk::gdk::Monitor> {
    let display = gtk::gdk::Display::default()?;
    let list = display.monitors();
    for i in 0..list.n_items() {
        if let Some(obj) = list.item(i)
            && let Ok(mon) = obj.downcast::<gtk::gdk::Monitor>()
            && mon.connector().as_deref() == Some(connector)
        {
            return Some(mon);
        }
    }
    None
}

pub fn run() -> i32 {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(code) => return code,
    };

    let flags = gio::ApplicationFlags::NON_UNIQUE;
    let app = gtk::Application::new(None::<&str>, flags);
    let is_shot = opts.shot_out.is_some();
    let initial_anchor = opts.anchor;
    let shot_out = opts.shot_out;
    let shot_tab = opts.shot_tab;

    let paths = Paths::from_env();
    let claimed = if is_shot {
        None
    } else {
        match claim(&paths) {
            Ok(Some(c)) => Some(c),
            // Started twice at once; the other one is opening.
            Ok(None) => return 0,
            Err(e) => {
                eprintln!("tender-board: {e:#}");
                return 1;
            }
        }
    };
    let (lock, listener) = claimed.unzip();
    let listener = RefCell::new(listener);

    let (tx, rx) = async_channel::unbounded::<Msg>();

    app.connect_activate(move |app| {
        let cfg = Config::load(&paths.config_file()).unwrap_or_default();
        crate::theme::apply(&cfg, &paths);

        let drawer = Drawer::new(app, tx.clone(), !is_shot);
        if let Some(out) = &shot_out {
            let (tab, detail) = match shot_tab.as_deref() {
                Some("ledger") | Some("log") => (Tab::Ledger, None),
                Some("resets") => (Tab::Resets, None),
                Some("overview") | None => (Tab::Overview, None),
                Some(service) => (Tab::Overview, Some(service.to_string())),
            };
            drawer.shoot(out.clone(), tab, detail, app.clone());
            return;
        }

        let tx_other = tx.clone();
        let drawers_guard = drawers::listen("tender", move || {
            let _ = tx_other.send_blocking(Msg::OtherDrawerOpened);
        })
        .ok();

        if let Some(listener) = listener.take() {
            let tx_sock = tx.clone();
            std::thread::spawn(move || serve(listener, tx_sock));
        }
        start_watches(&paths, tx.clone());

        let tx_tick = tx.clone();
        gtk::glib::timeout_add_local(Duration::from_secs(2), move || {
            let _ = tx_tick.send_blocking(Msg::Tick);
            gtk::glib::ControlFlow::Continue
        });

        std::mem::forget(app.hold());
        drawer.handle(Msg::Control {
            cmd: "show".into(),
            anchor: initial_anchor.clone(),
        });

        let d = drawer.clone();
        let rx = rx.clone();
        gtk::glib::spawn_future_local(async move {
            let _guard = drawers_guard;
            while let Ok(msg) = rx.recv().await {
                d.handle(msg);
            }
        });
    });

    let code = app.run_with_args::<&str>(&[]).into();
    drop(lock);
    code
}
