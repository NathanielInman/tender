//! The real binary against a fake Gemini API on loopback, in isolated directories.
#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tender_core::testing::TempDir;

const KEY: &str = "AIzaSyFAKE-test-key-0123456789abcdefghij";

#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    has_key: bool,
    body: String,
}

/// What the fake answers. `None` drops the connection without a word.
type Answer = Option<(u16, String, Vec<(&'static str, String)>)>;
type Handler = dyn Fn(&Req) -> Answer + Send + Sync;

struct Fake {
    root: String,
    log: Arc<Mutex<Vec<Req>>>,
}

fn read_request(s: &TcpStream) -> Option<Req> {
    let mut r = BufReader::new(s);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next()?.to_string(), parts.next()?.to_string());
    let (mut len, mut has_key) = (0usize, false);
    loop {
        let mut h = String::new();
        r.read_line(&mut h).ok()?;
        let h = h.trim();
        if h.is_empty() {
            break;
        }
        let (k, v) = h.split_once(':')?;
        match k.to_ascii_lowercase().as_str() {
            "content-length" => len = v.trim().parse().ok()?,
            "x-goog-api-key" => has_key = v.trim() == KEY,
            _ => {}
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    Some(Req {
        method,
        path,
        has_key,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

impl Fake {
    fn start(handler: impl Fn(&Req) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let seen = log.clone();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let (handler, seen) = (handler.clone(), seen.clone());
                std::thread::spawn(move || {
                    let Some(req) = read_request(&s) else { return };
                    seen.lock().unwrap().push(req.clone());
                    if let Some((status, body, headers)) = handler(&req) {
                        let extra: String = headers
                            .iter()
                            .map(|(k, v)| format!("{k}: {v}\r\n"))
                            .collect();
                        let _ = write!(
                            &s,
                            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n{extra}\r\n{body}",
                            body.len()
                        );
                    }
                });
            }
        });
        Self { root, log }
    }

    fn requests(&self) -> Vec<Req> {
        self.log.lock().unwrap().clone()
    }
}

fn ok(v: Value) -> Answer {
    Some((200, v.to_string(), vec![]))
}

fn status(code: u16, msg: &str) -> Answer {
    Some((
        code,
        json!({"error": {"code": code, "message": msg}}).to_string(),
        vec![],
    ))
}

/// A 2x2 PNG.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGPoOHABiBggFAA5jghhX3qUegAAAABJRU5ErkJggg==";

fn image_reply() -> Value {
    json!({
        "service_tier": "standard",
        "steps": [{"content": [{"type": "image", "data": PNG}]}],
        "usage": {
            "total_input_tokens": 17, "total_output_tokens": 1317, "total_thought_tokens": 760,
            "output_tokens_by_modality": [{"modality": "image", "tokens": 1120}]
        }
    })
}
const GEN_COST: f64 = 0.040803;

fn batch_item(key: &str) -> Value {
    json!({
        "metadata": {"key": key},
        "response": {
            "candidates": [{"content": {"parts": [
                {"inlineData": {"mimeType": "image/png", "data": PNG}}]}}],
            "usageMetadata": {
                "promptTokenCount": 17, "candidatesTokenCount": 1317, "thoughtsTokenCount": 760,
                "candidatesTokensDetails": [{"modality": "IMAGE", "tokenCount": 1120}]}
        }
    })
}
const BATCH_COST: f64 = 0.0204015;

fn batch(id: &str, state: &str, keys: &[&str]) -> Value {
    json!({
        "name": format!("batches/{id}"),
        "metadata": {
            "state": state,
            "output": {"inlinedResponses": {"inlinedResponses":
                keys.iter().map(|k| batch_item(k)).collect::<Vec<_>>()}}
        }
    })
}

struct Rig {
    dir: TempDir,
    api: String,
    key: bool,
}

impl Rig {
    fn new(fake: &Fake) -> Self {
        let dir = TempDir::new("cli");
        for d in ["state", "run", "home", "brain", "bin", "work"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        Self {
            dir,
            api: fake.root.clone(),
            key: true,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_tender"));
        let system = std::env::var("PATH").unwrap_or_default();
        c.args(args)
            .current_dir(self.path("work"))
            .env_clear()
            .env("PATH", format!("{}:{system}", self.path("bin").display()))
            .env("HOME", self.path("home"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("TENDER_CONFIG_DIR", self.path("config"))
            .env("TENDER_STATE_DIR", self.path("state"))
            .env("TENDER_RUNTIME_DIR", self.path("run/tender"))
            .env("TENDER_ANTIGRAVITY_BRAIN_DIR", self.path("brain"))
            .env("TENDER_API_ROOT", &self.api)
            .stdin(Stdio::null());
        if self.key {
            c.env("NANO_BANANA_API_KEY", KEY);
        }
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn spawn(&self, args: &[&str]) -> Child {
        self.cmd(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Run and require an exit code. Returns stdout and stderr together.
    fn expect(&self, code: i32, args: &[&str]) -> String {
        let out = self.run(args);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.code(), Some(code), "{args:?}: {text}");
        text
    }

    fn gen_args<'a>(&self, out: &'a str) -> Vec<&'a str> {
        vec!["gen", "-p", "a lamp", "-o", out, "--allow-paid"]
    }

    fn manifest(&self, outs: &[&str]) {
        let lines: Vec<String> = outs
            .iter()
            .map(|o| json!({"key": o, "prompt": o, "out": format!("{o}.png")}).to_string())
            .collect();
        std::fs::write(self.path("work/m.jsonl"), lines.join("\n")).unwrap();
    }

    fn submit(&self, code: i32, extra: &[&str]) -> String {
        let mut args = vec!["batch", "submit", "m.jsonl", "--allow-paid"];
        args.extend(extra);
        self.expect(code, &args)
    }

    fn rows(&self) -> Vec<Value> {
        std::fs::read_to_string(self.path("state/ledger.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn spent(&self) -> f64 {
        self.rows()
            .iter()
            .map(|r| r["cost_usd"].as_f64().unwrap())
            .sum()
    }

    fn state(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.path("state/state.json")).unwrap())
            .unwrap()
    }

    fn records(&self) -> Vec<String> {
        std::fs::read_dir(self.path("state/batches"))
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.ends_with(".json"))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Make a tracked batch look `hours` old.
    fn age(&self, id: &str, hours: i64) {
        let p = self.path(&format!("state/batches/{id}.json"));
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        v["created_at"] = json!(chrono::Utc::now() - chrono::Duration::hours(hours));
        std::fs::write(&p, v.to_string()).unwrap();
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn help_and_stray_arguments_never_run_the_command() {
    let fake = Fake::start(|_| ok(image_reply()));
    let rig = Rig::new(&fake);
    rig.expect(0, &["lock"]);
    rig.expect(0, &["deposit", "40"]);
    let before = rig.state();
    for (code, args) in [
        (0, &["unlock", "--help"][..]),
        (0, &["lock-toggle", "-h"]),
        (0, &["gen", "--help"]),
        (0, &["batch", "--help"]),
        (0, &["batch", "submit", "--help"]),
        (2, &["unlock", "now"]),
        (2, &["unlock", "--dry-run"]),
        (2, &["topup", "5", "--dry-run"]),
        (2, &["topup", "5", "6"]),
        (2, &["topup", "1e308"]),
        (2, &["topup", "nan"]),
        (2, &["deposit", "50", "60"]),
        (2, &["deposit", "-5"]),
        (2, &["status", "--jsn"]),
        (2, &["batch", "cancel"]),
        (2, &["batch", "cancel", ""]),
        (2, &["batch", "cancel", "../models/x"]),
        (
            2,
            &[
                "gen",
                "-p",
                "x",
                "-o",
                "x.png",
                "--allow-paid",
                "--tag",
                "--dry-run",
            ],
        ),
        (2, &["gen", "-p", "x", "stray", "-o", "x.png"]),
        (2, &["nope"]),
    ] {
        rig.expect(code, args);
    }
    assert_eq!(rig.state(), before);
    assert!(fake.requests().is_empty());
}

#[test]
fn a_lock_and_topup_made_during_a_call_survive_it() {
    let fake = Fake::start(|_| {
        std::thread::sleep(Duration::from_millis(1500));
        ok(image_reply())
    });
    let rig = Rig::new(&fake);
    let call = rig.spawn(&rig.gen_args("a.png"));
    let start = Instant::now();
    while fake.requests().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    }
    rig.expect(0, &["lock"]);
    rig.expect(0, &["topup", "25"]);
    assert!(call.wait_with_output().unwrap().status.success());
    assert_eq!(rig.state()["api_locked"], json!(true));
    assert_eq!(rig.state()["deposit_usd"], json!(125.0));
    assert!(rig.path("work/a.png").is_file());
    assert!(close(rig.spent(), GEN_COST));
    rig.expect(5, &rig.gen_args("b.png"));
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn requests_that_could_not_be_saved_are_never_sent() {
    let fake = Fake::start(|_| ok(image_reply()));
    let rig = Rig::new(&fake);
    std::fs::create_dir(rig.path("work/dir.png")).unwrap();
    std::fs::write(rig.path("work/old.png"), b"mine").unwrap();
    for out in ["dir.png", "old.png", "/proc/x/y.png", "/", "noext"] {
        rig.expect(1, &rig.gen_args(out));
        let mut dry = rig.gen_args(out);
        dry.push("--dry-run");
        rig.expect(1, &dry);
    }
    let mut bad = rig.gen_args("ok.png");
    bad.extend(["--aspect", "17:3"]);
    rig.expect(1, &bad);
    let mut bad = rig.gen_args("ok.png");
    bad.extend(["--ref", "none.png"]);
    rig.expect(1, &bad);
    assert!(fake.requests().is_empty());
    assert!(rig.rows().is_empty());

    let mut again = rig.gen_args("old.png");
    again.push("--overwrite");
    rig.expect(0, &again);
    assert_ne!(std::fs::read(rig.path("work/old.png")).unwrap(), b"mine");
}

#[test]
fn a_paid_image_that_cannot_be_written_is_logged_and_kept() {
    let blocked: Arc<Mutex<Option<PathBuf>>> = Arc::default();
    let b = blocked.clone();
    let fake = Fake::start(move |_| {
        // The destination turns into a directory while the call is out.
        std::fs::create_dir(b.lock().unwrap().as_ref().unwrap()).unwrap();
        ok(image_reply())
    });
    let rig = Rig::new(&fake);
    *blocked.lock().unwrap() = Some(rig.path("work/a.png"));
    let mut args = rig.gen_args("a.png");
    args.push("--overwrite");
    let text = rig.expect(3, &args);
    assert!(close(rig.spent(), GEN_COST));
    let kept: Vec<_> = std::fs::read_dir(rig.path("state/recovered"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(kept.len(), 1);
    assert!(text.contains(kept[0].file_name().to_str().unwrap()));
}

#[test]
fn a_refusal_that_cost_money_is_logged_with_its_reason() {
    let fake = Fake::start(|_| {
        let mut v = image_reply();
        v["steps"] = json!([{"content": [{"type": "text", "text": "I can't draw that."}]}]);
        ok(v)
    });
    let rig = Rig::new(&fake);
    let text = rig.expect(3, &rig.gen_args("a.png"));
    assert!(text.contains("I can't draw that."), "{text}");
    assert!(close(rig.spent(), GEN_COST));
}

#[test]
fn lost_answers_rate_limits_and_server_errors_have_their_own_codes() {
    let fake = Fake::start(|r| {
        if r.body.contains("drop") {
            None
        } else if r.body.contains("slow down") {
            status(429, "quota")
        } else {
            status(400, "blocked")
        }
    });
    let rig = Rig::new(&fake);
    let send =
        |code: i32, p: &str| rig.expect(code, &["gen", "-p", p, "-o", "a.png", "--allow-paid"]);
    let text = send(4, "drop");
    assert!(text.contains("Do not retry"), "{text}");
    // It may have been billed, so the cap counts it.
    assert!(close(rig.spent(), 0.041));
    send(6, "slow down");
    send(1, "no");
    assert!(close(rig.spent(), 0.041));

    let nobody = Rig {
        api: "http://127.0.0.1:9".into(),
        ..Rig::new(&fake)
    };
    let text = nobody.expect(1, &nobody.gen_args("a.png"));
    assert!(text.contains("nothing was sent"), "{text}");
    assert!(nobody.rows().is_empty());
}

#[test]
fn the_key_is_never_stored_printed_or_sent_elsewhere() {
    let other = Fake::start(|_| ok(image_reply()));
    let to = other.root.clone();
    let fake = Fake::start(move |r| {
        if r.body.contains("redirect") {
            Some((307, String::new(), vec![("Location", format!("{to}/x"))]))
        } else if r.body.contains("echo") {
            status(403, &format!("Consumer 'api_key:{KEY}' has been suspended"))
        } else {
            Some((302, String::new(), vec![("Location", format!("{to}/y"))]))
        }
    });
    let rig = Rig::new(&fake);
    let mut seen = rig.expect(1, &["gen", "-p", "redirect", "-o", "a.png", "--allow-paid"]);
    seen += &rig.expect(1, &["gen", "-p", "echo", "-o", "a.png", "--allow-paid"]);
    seen += &rig.expect(1, &["batch", "status", "b1"]);
    seen += &rig.expect(0, &["status"]);
    seen += &std::fs::read_to_string(rig.path("state/state.json")).unwrap();
    seen += &std::fs::read_to_string(rig.path("state/ledger.jsonl")).unwrap();
    assert!(!seen.contains("AIza"), "{seen}");
    assert!(seen.contains("[REDACTED]"));
    assert!(fake.requests().iter().all(|r| r.has_key));
    assert!(other.requests().is_empty());
    let wild = Rig {
        api: "http://192.0.2.1:80".into(),
        ..Rig::new(&fake)
    };
    let text = wild.expect(1, &wild.gen_args("a.png"));
    assert!(text.contains("127.0.0.1"), "{text}");
}

#[test]
fn the_cap_stops_a_batch_before_it_is_sent_and_counts_one_in_progress() {
    let fake = Fake::start(|r| match r.method.as_str() {
        "POST" => ok(json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_PENDING"}})),
        _ => ok(batch("b1", "BATCH_STATE_RUNNING", &[])),
    });
    let rig = Rig::new(&fake);
    rig.expect(0, &["deposit", "0.05"]);
    rig.manifest(&["a", "b", "c"]);
    rig.submit(5, &[]);
    rig.submit(5, &["--dry-run"]);
    assert!(fake.requests().is_empty());

    rig.manifest(&["a", "b"]);
    rig.submit(0, &[]);
    // $0.04 is bought but not collected; $0.02 more does not fit.
    rig.manifest(&["c"]);
    rig.submit(5, &[]);
    rig.expect(5, &rig.gen_args("d.png"));
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn a_lost_submit_is_not_bought_twice_and_can_be_recovered() {
    let name: Arc<Mutex<Option<String>>> = Arc::default();
    let n = name.clone();
    let fake = Fake::start(move |r| {
        if r.path.ends_with(":batchGenerateContent") {
            let v: Value = serde_json::from_str(&r.body).unwrap();
            *n.lock().unwrap() = v["batch"]["displayName"].as_str().map(str::to_string);
            None
        } else if r.path.starts_with("/v1beta/batches?") {
            if r.path.contains("pageToken=p2") {
                let mut b = batch("b9", "BATCH_STATE_SUCCEEDED", &["a", "b"]);
                b["metadata"]["displayName"] = json!(*n.lock().unwrap());
                ok(json!({"operations": [b]}))
            } else {
                ok(
                    json!({"operations": [batch("other", "BATCH_STATE_SUCCEEDED", &[])], "nextPageToken": "p2"}),
                )
            }
        } else {
            ok(batch("b9", "BATCH_STATE_SUCCEEDED", &["a", "b"]))
        }
    });
    let rig = Rig::new(&fake);
    rig.manifest(&["a", "b"]);
    let text = rig.submit(4, &[]);
    assert!(text.contains("Do not resubmit"), "{text}");
    rig.submit(4, &[]);
    assert_eq!(fake.requests().len(), 1, "bought twice");
    rig.expect(4, &["batch", "collect"]);

    let text = rig.expect(0, &["batch", "recover"]);
    assert!(text.contains("batches/b9"), "{text}");
    assert_eq!(rig.records(), ["b9.json"]);
    rig.expect(0, &["batch", "collect", "b9"]);
    assert!(close(rig.spent(), 2.0 * BATCH_COST));
    assert!(rig.path("work/a.png").is_file());
}

#[test]
fn a_submit_the_api_never_saw_can_be_given_up_and_sent_again() {
    let first: Arc<Mutex<bool>> = Arc::new(Mutex::new(true));
    let fake = Fake::start(move |r| {
        if r.path.starts_with("/v1beta/batches?") {
            return ok(json!({}));
        }
        if std::mem::take(&mut *first.lock().unwrap()) {
            return None;
        }
        ok(json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_PENDING"}}))
    });
    let rig = Rig::new(&fake);
    rig.manifest(&["a"]);
    rig.submit(4, &[]);
    rig.expect(1, &["batch", "recover"]);
    let id = rig.records()[0].replace(".json", "");
    rig.expect(1, &["batch", "discard", &id]);
    rig.expect(0, &["batch", "discard", &id, "--force"]);
    rig.submit(0, &[]);
}

#[test]
fn a_rejected_submit_leaves_nothing_behind() {
    let fake = Fake::start(|_| status(400, "bad request"));
    let rig = Rig::new(&fake);
    rig.manifest(&["a"]);
    rig.submit(1, &[]);
    assert!(rig.records().is_empty());
    assert!(close(rig.spent(), 0.0));
}

#[test]
fn collecting_twice_at_once_bills_once() {
    let fake = Fake::start(|r| match r.method.as_str() {
        "POST" => ok(json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_PENDING"}})),
        _ => {
            std::thread::sleep(Duration::from_millis(700));
            ok(batch("b1", "BATCH_STATE_SUCCEEDED", &["a", "b"]))
        }
    });
    let rig = Rig::new(&fake);
    rig.manifest(&["a", "b"]);
    rig.submit(0, &[]);
    let one = rig.spawn(&["batch", "collect", "b1"]);
    let two = rig.spawn(&["batch", "collect", "--all"]);
    assert!(one.wait_with_output().unwrap().status.success());
    assert!(two.wait_with_output().unwrap().status.success());
    assert_eq!(rig.rows().len(), 2);
    assert!(close(rig.spent(), 2.0 * BATCH_COST));
    assert!(!rig.path("work/a-2.png").exists());
}

#[test]
fn images_that_could_not_be_written_stay_collectable() {
    let fake = Fake::start(|r| match r.method.as_str() {
        "POST" => ok(json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_PENDING"}})),
        _ => ok(batch("b1", "BATCH_STATE_SUCCEEDED", &["sub/a"])),
    });
    let rig = Rig::new(&fake);
    rig.manifest(&["sub/a"]);
    rig.submit(0, &[]);
    std::fs::write(rig.path("work/sub"), b"in the way").unwrap();
    rig.expect(3, &["batch", "collect", "b1"]);
    rig.expect(3, &["batch", "collect", "--all"]);
    std::fs::remove_file(rig.path("work/sub")).unwrap();
    rig.expect(0, &["batch", "collect", "--all"]);
    assert!(rig.path("work/sub/a.png").is_file());
    assert!(close(rig.spent(), BATCH_COST));
    let text = rig.expect(0, &["batch", "collect", "b1"]);
    assert!(text.contains("already collected"));
}

#[test]
fn one_bad_batch_does_not_hide_the_others() {
    let fake = Fake::start(|r| {
        if r.method == "POST" {
            let v: Value = serde_json::from_str(&r.body).unwrap();
            let id = v["batch"]["displayName"].as_str().unwrap();
            let id = id.split('-').next().unwrap().to_string();
            return ok(
                json!({"name": format!("batches/{id}"), "metadata": {"state": "BATCH_STATE_PENDING"}}),
            );
        }
        match r.path.rsplit('/').next().unwrap() {
            "gone" => status(404, "not found"),
            "broken" => status(500, "oops"),
            "failed" => {
                ok(json!({"name": "batches/failed", "done": true, "error": {"message": "no luck"}}))
            }
            id => ok(batch(id, "BATCH_STATE_SUCCEEDED", &["good"])),
        }
    });
    let rig = Rig::new(&fake);
    for id in ["gone", "broken", "failed", "good"] {
        rig.manifest(&[id]);
        rig.submit(0, &["--name", id]);
    }
    rig.age("gone", 3);
    let out = rig.run(&["batch", "collect", "--all", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["collected"][0]["short_id"], json!("good"));
    assert_eq!(v["errors"][0]["id"], json!("broken"));
    assert_eq!(v["failed"].as_array().unwrap().len(), 2);
    assert!(v.to_string().contains("no luck"));
    assert!(rig.path("work/good.png").is_file());
    // Dead ones are not asked about again.
    let before = fake.requests().len();
    rig.expect(1, &["batch", "status"]);
    assert_eq!(fake.requests().len(), before + 1);
}

#[test]
fn a_batch_that_finished_before_the_cancel_keeps_its_images() {
    let state = Arc::new(Mutex::new("BATCH_STATE_RUNNING"));
    let s = state.clone();
    let fake = Fake::start(move |r| {
        if r.path.ends_with(":cancel") {
            *s.lock().unwrap() = "BATCH_STATE_SUCCEEDED";
            return ok(json!({}));
        }
        match r.method.as_str() {
            "POST" => {
                ok(json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_PENDING"}}))
            }
            _ => ok(batch("b1", *s.lock().unwrap(), &["a"])),
        }
    });
    let rig = Rig::new(&fake);
    rig.manifest(&["a"]);
    rig.submit(0, &[]);
    let text = rig.expect(1, &["batch", "cancel", "b1"]);
    assert!(text.contains("collect it"), "{text}");
    rig.expect(0, &["batch", "collect", "--all"]);
    assert!(rig.path("work/a.png").is_file());
}

#[test]
fn waiting_survives_failed_checks() {
    let polls = Arc::new(Mutex::new(0));
    let p = polls.clone();
    let fake = Fake::start(move |r| {
        if r.method == "POST" {
            return ok(json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_PENDING"}}));
        }
        let mut n = p.lock().unwrap();
        *n += 1;
        match *n {
            1 => status(503, "busy"),
            2 => None,
            _ => ok(batch("b1", "BATCH_STATE_SUCCEEDED", &["a"])),
        }
    });
    let rig = Rig::new(&fake);
    rig.manifest(&["a"]);
    rig.submit(0, &["--wait", "--poll-secs", "5"]);
    assert!(rig.path("work/a.png").is_file());
    assert_eq!(*polls.lock().unwrap(), 3);
}

#[test]
fn collecting_does_not_lift_an_exhausted_balance() {
    let fake = Fake::start(|r| {
        if r.path.ends_with("/interactions") {
            return status(402, "depleted");
        }
        match r.method.as_str() {
            "POST" => {
                ok(json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_PENDING"}}))
            }
            _ => ok(batch("b1", "BATCH_STATE_SUCCEEDED", &["a"])),
        }
    });
    let rig = Rig::new(&fake);
    rig.manifest(&["a"]);
    rig.submit(0, &[]);
    rig.expect(1, &rig.gen_args("x.png"));
    rig.expect(0, &["batch", "collect", "b1"]);
    assert!(rig.state()["exhausted_402_at"].is_string());
    rig.expect(5, &rig.gen_args("x.png"));
    rig.expect(0, &["topup", "5"]);
    assert!(rig.state()["exhausted_402_at"].is_null());
}

#[test]
fn file_mode_uploads_then_downloads_results() {
    let fake = Fake::start(|r| {
        let host = r.path.as_str();
        if host.starts_with("/upload/") {
            // The upload address comes back on the same loopback root.
            return Some((
                200,
                String::new(),
                vec![("x-goog-upload-url", "PLACEHOLDER".to_string())],
            ));
        }
        ok(json!({}))
    });
    // An upload address off Google's hosts is refused before any image data leaves.
    let rig = Rig::new(&fake);
    rig.manifest(&["a"]);
    let text = rig.submit(1, &["--file-mode"]);
    assert!(text.contains("refusing to upload"), "{text}");
    assert!(rig.records().is_empty());

    let root: Arc<Mutex<String>> = Arc::default();
    let at = root.clone();
    let fake = Fake::start(move |r| {
        if r.path == "/upload/v1beta/files" {
            let url = format!("{}/session/1", at.lock().unwrap());
            return Some((200, String::new(), vec![("x-goog-upload-url", url)]));
        }
        if r.path == "/session/1" {
            assert!(!r.has_key);
            return ok(json!({"file": {"name": "files/in1"}}));
        }
        if r.path.ends_with(":batchGenerateContent") {
            assert!(r.body.contains("files/in1"));
            return ok(json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_PENDING"}}));
        }
        if r.path == "/download/v1beta/files/out1:download?alt=media" {
            let line = json!({"key": "a", "response": batch_item("a")["response"]});
            return Some((200, format!("{line}\n"), vec![]));
        }
        ok(
            json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_SUCCEEDED",
            "output": {"responsesFile": "files/out1"}}}),
        )
    });
    *root.lock().unwrap() = fake.root.clone();
    let rig = Rig::new(&fake);
    rig.manifest(&["a"]);
    rig.submit(0, &["--file-mode"]);
    rig.expect(0, &["batch", "collect", "b1"]);
    assert!(rig.path("work/a.png").is_file());
    assert!(close(rig.spent(), BATCH_COST));
}

#[test]
fn what_was_approved_is_what_gets_submitted() {
    let fake = Fake::start(|_| {
        ok(json!({"name": "batches/b1", "metadata": {"state": "BATCH_STATE_PENDING"}}))
    });
    let mut rig = Rig::new(&fake);
    rig.key = false;
    rig.manifest(&["a", "b"]);
    // This broker takes its time: the manifest grows while approval is pending.
    let grow = json!({"key": "c", "prompt": "c", "out": "c.png"});
    let stub = rig.path("bin/broker");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho \"$4\" > {reason}\nprintf '\\n%s' '{grow}' >> m.jsonl\nwhile [ \"$1\" != -- ]; do shift; done; shift\nNANO_BANANA_API_KEY={KEY} exec \"$@\"\n",
            reason = rig.path("reason").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    rig.submit(0, &["--tag", "t"]);
    let reason = std::fs::read_to_string(rig.path("reason")).unwrap();
    assert!(
        reason.contains("2 images") && reason.contains("$0.04"),
        "{reason}"
    );
    let sent = &fake.requests()[0].body;
    assert_eq!(sent.matches("\"metadata\"").count(), 2);
    let left: Vec<_> = std::fs::read_dir(rig.path("run/tender"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("manifest-"))
        .collect();
    assert!(left.is_empty(), "the snapshot was left behind");

    // A prompt that looks like an option survives the trip.
    rig.expect(
        3,
        &["gen", "--prompt=--help me", "-o", "a.png", "--allow-paid"],
    );
    assert!(fake.requests()[1].body.contains("--help me"));
}

#[test]
fn damaged_state_is_shown_and_refused() {
    let fake = Fake::start(|_| ok(image_reply()));
    let rig = Rig::new(&fake);
    std::fs::write(rig.path("state/state.json"), "{\"api_locked\": true, \"dep").unwrap();
    rig.expect(1, &["status"]);
    rig.expect(1, &["doctor"]);
    rig.expect(1, &rig.gen_args("a.png"));
    assert!(fake.requests().is_empty());

    let mut bar = rig.spawn(&["bar"]);
    let mut line = String::new();
    BufReader::new(bar.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["class"], json!("error"));
    bar.kill().unwrap();
    bar.wait().unwrap();
}

#[test]
fn an_unreadable_ledger_blocks_spending_until_repaired() {
    let fake = Fake::start(|_| ok(image_reply()));
    let rig = Rig::new(&fake);
    rig.expect(0, &["record-spend", "5"]);
    let p = rig.path("state/ledger.jsonl");
    let mut raw = std::fs::read_to_string(&p).unwrap();
    raw.push_str("{\"ts\":\"20");
    std::fs::write(&p, raw).unwrap();
    rig.expect(0, &["record-spend", "50"]);
    rig.expect(5, &rig.gen_args("a.png"));
    rig.expect(0, &["ledger", "--repair"]);
    assert!(close(rig.spent(), 55.0));
    rig.expect(0, &rig.gen_args("a.png"));
}

#[test]
fn the_bar_stops_when_its_reader_goes_away() {
    let fake = Fake::start(|_| ok(json!({})));
    let rig = Rig::new(&fake);
    let mut bar = rig.spawn(&["bar"]);
    let mut out = BufReader::new(bar.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert!(line.contains("\"idle\""), "{line}");
    drop(out);
    let start = Instant::now();
    while bar.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(10), "still polling");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn many_processes_can_record_and_top_up_at_once() {
    let fake = Fake::start(|_| ok(json!({})));
    let rig = Rig::new(&fake);
    let kids: Vec<Child> = (0..30)
        .flat_map(|_| {
            [
                rig.spawn(&["record-spend", "0.10"]),
                rig.spawn(&["topup", "1"]),
            ]
        })
        .collect();
    for k in kids {
        assert!(k.wait_with_output().unwrap().status.success());
    }
    assert!(close(rig.spent(), 3.0));
    assert_eq!(rig.state()["deposit_usd"], json!(130.0));
}
