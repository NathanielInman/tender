//! The Waybar module and the drawer toggle.

use anyhow::Result;
use chrono::Utc;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tender_core::Ctx;
use tender_core::antigravity::TranscriptScanner;
use tender_core::lamp::Lamp;
use tender_core::paths::Paths;
use tender_core::snapshot::Snapshot;

use crate::args::none;

/// Whether whatever read our output has gone away. Waybar dying must not leave a poller behind.
#[cfg(unix)]
fn reader_gone() -> bool {
    let mut fd = libc::pollfd {
        fd: 1,
        events: 0,
        revents: 0,
    };
    // SAFETY: `fd` is one valid pollfd for the duration of the call.
    let n = unsafe { libc::poll(&mut fd, 1, 0) };
    n > 0 && fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
}

#[cfg(not(unix))]
fn reader_gone() -> bool {
    false
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn build(scanner: &mut TranscriptScanner) -> Lamp {
    let now = Utc::now();
    Ctx::from_env()
        .and_then(|ctx| Snapshot::load(&ctx, scanner, now).map(|s| Lamp::build(&s, &ctx.cfg, now)))
        .unwrap_or_else(|e| Lamp::error(&e))
}

pub fn bar(rest: &[String]) -> Result<i32> {
    none("bar", rest)?;
    let paths = Paths::from_env();
    let watched = [
        paths.state_file(),
        paths.ledger_file(),
        paths.config_file(),
        paths.active_dir(),
        paths.batches_dir(),
        paths.credits_file(),
        paths.credits_ledger_file(),
    ];
    let mut reader = CreditReader::default();
    let mut out = std::io::stdout().lock();
    let mut scanner = TranscriptScanner::default();
    let mut last_line = String::new();
    let mut last_eval: Option<Instant> = None;
    let mut seen: Vec<Option<SystemTime>> = Vec::new();

    while !reader_gone() {
        let now: Vec<_> = watched.iter().map(|p| mtime(p)).collect();
        let due = last_eval.is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
        if due || now != seen {
            seen = now;
            last_eval = Some(Instant::now());
            reader.tick(&paths);
            let line = build(&mut scanner).with_pango_tooltip().to_json_line();
            if line != last_line {
                if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                    break;
                }
                last_line = line;
            }
        }
        std::thread::sleep(Duration::from_millis(350));
    }
    Ok(0)
}

/// Reads credit balances now and then, only through a broker grant that is already live (an
/// agent or person just used that service). It never asks for one: no window ever pops up.
#[derive(Default)]
struct CreditReader {
    last: Option<Instant>,
    child: Option<std::process::Child>,
}

impl CreditReader {
    fn tick(&mut self, paths: &Paths) {
        if let Some(c) = &mut self.child {
            match c.try_wait() {
                Ok(None) => return,
                _ => self.child = None,
            }
        }
        let Ok(cfg) = tender_core::config::Config::load(&paths.config_file()) else {
            return;
        };
        let every = Duration::from_secs(cfg.credit_read_every_mins * 60);
        let readable = cfg
            .credits
            .iter()
            .any(|(k, c)| tender_core::credits::key_env(c.reader(k)).is_some());
        if every.is_zero() || !readable || self.last.is_some_and(|t| t.elapsed() < every) {
            return;
        }
        self.last = Some(Instant::now());
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        self.child = std::process::Command::new(exe)
            .args(["credits", "read", "--if-granted", "--quiet"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok();
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn board_exe() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("tender-board")))
        .filter(|p| p.is_file())
}

#[cfg(unix)]
pub fn toggle(cmd: &'static str, rest: &[String]) -> Result<i32> {
    use anyhow::Context;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let a = crate::args::Spec {
        cmd,
        values: &[],
        repeatable: &[],
        flags: &["--center"],
        max_positional: 0,
    }
    .parse(rest)?;
    let paths = Paths::from_env();
    // A broken config must not stop the drawer, which is where it is explained.
    let cfg = tender_core::config::Config::load(&paths.config_file()).unwrap_or_default();
    let hint = tender_core::waybar::load_layout()
        .unwrap_or_default()
        .hint();
    let anchor = bar_anchor::anchor(&cfg.bar.namespace, hint, a.flag("--center"));
    let msg = serde_json::json!({ "cmd": cmd, "anchor": anchor });

    if let Ok(mut sock) = UnixStream::connect(paths.board_socket()) {
        writeln!(sock, "{msg}")?;
        sock.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut resp = String::new();
        BufReader::new(sock)
            .read_line(&mut resp)
            .context("tender-board is running but not answering (`pkill tender-board`)")?;
        return Ok(0);
    }

    let exe = board_exe().unwrap_or_else(|| PathBuf::from("tender-board"));
    std::fs::create_dir_all(&paths.runtime_dir)?;
    let log = std::fs::File::create(paths.board_log())?;
    let mut command = Command::new(&exe);
    if let Some(a) = &anchor {
        command.arg("--anchor").arg(serde_json::to_string(a)?);
    }
    command
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // SAFETY: setsid is async-signal-safe and touches nothing of ours.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command
        .spawn()
        .with_context(|| format!("spawning `{}`", exe.display()))?;
    Ok(0)
}

#[cfg(not(unix))]
pub fn toggle(_cmd: &'static str, _rest: &[String]) -> Result<i32> {
    anyhow::bail!("tender-board is only supported on Linux Wayland");
}
