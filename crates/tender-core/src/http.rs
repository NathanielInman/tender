//! HTTP to the Gemini API: one client that keeps the key on Google's hosts and out of every
//! stored or printed message, and says whether a failed request could have been billed.

use anyhow::{Context, Result, anyhow, bail};
use std::time::Duration;

use crate::error::{Kind, coded};

const GOOGLE_ROOT: &str = "https://generativelanguage.googleapis.com";

// ureq v3 defaults read_to_string() to a 10 MiB limit; raise limits explicitly by endpoint type.
pub const MAX_CONTROL_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_IMAGE_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_BATCH_RESPONSE_BYTES: u64 = 512 * 1024 * 1024;

/// Longest API message kept in a file or printed.
const MAX_MESSAGE_CHARS: usize = 600;

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub body: String,
}

impl Reply {
    pub fn is_ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

#[derive(Debug)]
pub enum SendError {
    /// The request never reached the API, so it cannot have been billed.
    NotSent(String),
    /// The API may have acted on it. `status` is set when only the body was lost.
    Unknown { status: Option<u16>, msg: String },
}

impl SendError {
    pub fn msg(&self) -> &str {
        match self {
            Self::NotSent(m) | Self::Unknown { msg: m, .. } => m,
        }
    }
}

pub struct ApiClient {
    root: String,
    key: String,
    agent: ureq::Agent,
}

fn not_sent(e: &ureq::Error) -> bool {
    use ureq::{Error, Timeout};
    match e {
        Error::Timeout(Timeout::Resolve | Timeout::Connect)
        | Error::HostNotFound
        | Error::ConnectionFailed
        | Error::BadUri(_)
        | Error::Http(_)
        | Error::InvalidProxyUrl
        | Error::RequireHttpsOnly(_)
        | Error::Tls(_)
        | Error::Rustls(_) => true,
        Error::Io(io) => matches!(
            io.kind(),
            std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::HostUnreachable
                | std::io::ErrorKind::NetworkUnreachable
                | std::io::ErrorKind::AddrNotAvailable
        ),
        _ => false,
    }
}

/// Remove anything that looks like a Google API key.
fn mask_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("AIza") {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .unwrap_or(tail.len());
        if end >= 20 {
            out.push_str("[REDACTED]");
        } else {
            out.push_str(&tail[..end]);
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

pub fn scrub(key: &str, text: &str) -> String {
    let masked = if key.len() >= 8 {
        mask_keys(&text.replace(key, "[REDACTED]"))
    } else {
        mask_keys(text)
    };
    let mut chars = masked.chars();
    let head: String = chars.by_ref().take(MAX_MESSAGE_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn host_of(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') {
        return None;
    }
    authority.split(':').next()
}

impl ApiClient {
    /// Reads `NANO_BANANA_API_KEY`. `TENDER_API_ROOT` may point at a loopback test server only.
    pub fn from_env() -> Result<Self> {
        let key = std::env::var("NANO_BANANA_API_KEY").map_err(|_| {
            anyhow!("NANO_BANANA_API_KEY is not set; run via `tender` (auto-wraps with `broker`)")
        })?;
        let key = key.trim().to_string();
        if key.is_empty() {
            bail!("NANO_BANANA_API_KEY is empty");
        }
        match std::env::var("TENDER_API_ROOT") {
            Ok(root) if !root.is_empty() => Self::loopback(&root, &key),
            _ => Ok(Self::build(GOOGLE_ROOT, &key, true)),
        }
    }

    pub fn loopback(root: &str, key: &str) -> Result<Self> {
        let port_ok = root
            .strip_prefix("http://127.0.0.1:")
            .is_some_and(|p| p.parse::<u16>().is_ok());
        if !port_ok {
            bail!("TENDER_API_ROOT must be http://127.0.0.1:<port>");
        }
        Ok(Self::build(root, key, false))
    }

    fn build(root: &str, key: &str, https_only: bool) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .https_only(https_only)
            // ureq drops only Authorization and Cookie when a redirect changes host.
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_send_body(Some(Duration::from_secs(600)))
            .timeout_recv_response(Some(Duration::from_secs(180)))
            .timeout_recv_body(Some(Duration::from_secs(900)))
            .build()
            .into();
        Self {
            root: root.to_string(),
            key: key.to_string(),
            agent,
        }
    }

    /// Safe to store and print.
    pub fn scrub(&self, text: &str) -> String {
        scrub(&self.key, text)
    }

    fn sent<T>(&self, what: &str, res: Result<T, ureq::Error>) -> Result<T, SendError> {
        res.map_err(|e| {
            let msg = self.scrub(&format!("{what}: {e}"));
            if not_sent(&e) {
                SendError::NotSent(msg)
            } else {
                SendError::Unknown { status: None, msg }
            }
        })
    }

    fn reply(
        &self,
        what: &str,
        mut resp: ureq::http::Response<ureq::Body>,
        max: u64,
    ) -> Result<Reply, SendError> {
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .with_config()
            .limit(max)
            .read_to_string()
            .map_err(|e| SendError::Unknown {
                status: Some(status),
                msg: self.scrub(&format!("{what}: reading the response: {e}")),
            })?;
        Ok(Reply { status, body })
    }

    pub fn post_json(
        &self,
        path: &str,
        headers: &[(&str, &str)],
        json: &str,
        max: u64,
    ) -> Result<Reply, SendError> {
        let mut req = self
            .agent
            .post(format!("{}{path}", self.root))
            .header("x-goog-api-key", &self.key)
            .header("Content-Type", "application/json");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = self.sent(path, req.send(json))?;
        self.reply(path, resp, max)
    }

    /// GET, following redirects itself so the key never reaches a host outside Google.
    pub fn get(&self, path: &str, max: u64) -> Result<Reply> {
        let mut url = format!("{}{path}", self.root);
        for _ in 0..4 {
            let trusted = url.starts_with(&format!("{}/", self.root))
                || host_of(&url).is_some_and(|h| h.ends_with(".googleapis.com"));
            let mut req = self.agent.get(&url);
            if trusted {
                req = req.header("x-goog-api-key", &self.key);
            }
            let resp = self
                .sent(path, req.call())
                .map_err(|e| anyhow!(e.msg().to_string()))?;
            if matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                let next = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| anyhow!("{path}: redirect without a location"))?;
                if host_of(next).is_none() {
                    bail!("{path}: refusing a redirect that is not plain https");
                }
                url = next.to_string();
                continue;
            }
            return self
                .reply(path, resp, max)
                .map_err(|e| anyhow!(e.msg().to_string()));
        }
        bail!("{path}: too many redirects")
    }

    /// Upload through the Files API resumable protocol and return the `files/...` name.
    pub fn upload_jsonl(&self, display_name: &str, bytes: &[u8]) -> Result<String> {
        let meta = serde_json::to_string(&serde_json::json!({
            "file": { "displayName": format!("{display_name}.jsonl") }
        }))?;
        let start = self
            .agent
            .post(format!("{}/upload/v1beta/files", self.root))
            .header("x-goog-api-key", &self.key)
            .header("X-Goog-Upload-Protocol", "resumable")
            .header("X-Goog-Upload-Command", "start")
            .header(
                "X-Goog-Upload-Header-Content-Length",
                bytes.len().to_string(),
            )
            .header("X-Goog-Upload-Header-Content-Type", "application/jsonl")
            .header("Content-Type", "application/json")
            .send(meta);
        let start = self
            .sent("starting the batch upload", start)
            .map_err(|e| anyhow!(e.msg().to_string()))?;
        let upload_url = start
            .headers()
            .get("x-goog-upload-url")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let reply = self
            .reply(
                "starting the batch upload",
                start,
                MAX_CONTROL_RESPONSE_BYTES,
            )
            .map_err(|e| anyhow!(e.msg().to_string()))?;
        if !reply.is_ok() {
            return Err(self.status_error("batch upload", &reply));
        }
        let upload_url = upload_url.context("missing x-goog-upload-url from the Files API")?;
        let same_root = upload_url.starts_with(&format!("{}/", self.root));
        if !same_root && !host_of(&upload_url).is_some_and(|h| h.ends_with(".googleapis.com")) {
            bail!("refusing to upload to a host outside googleapis.com");
        }

        let fin = self
            .agent
            .post(&upload_url)
            .header("X-Goog-Upload-Offset", "0")
            .header("X-Goog-Upload-Command", "upload, finalize")
            .header("Content-Type", "application/jsonl")
            .send(bytes);
        let fin = self
            .sent("uploading the batch", fin)
            .and_then(|r| self.reply("uploading the batch", r, MAX_CONTROL_RESPONSE_BYTES))
            .map_err(|e| anyhow!(e.msg().to_string()))?;
        if !fin.is_ok() {
            return Err(self.status_error("batch upload", &fin));
        }
        let parsed: serde_json::Value =
            serde_json::from_str(&fin.body).context("parsing the Files API upload response")?;
        let name = parsed
            .pointer("/file/name")
            .or_else(|| parsed.get("name"))
            .and_then(|v| v.as_str())
            .context("missing file name in the Files API upload response")?;
        Ok(if name.starts_with("files/") {
            name.to_string()
        } else {
            format!("files/{name}")
        })
    }

    /// An error for a non-2xx reply, with the rate-limit exit code for 429.
    pub fn status_error(&self, what: &str, reply: &Reply) -> anyhow::Error {
        let msg = format!(
            "{what} failed (HTTP {}): {}",
            reply.status,
            self.scrub(reply.body.trim())
        );
        if reply.status == 429 {
            coded(Kind::RateLimited, msg)
        } else {
            anyhow!(msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_never_survive_scrubbing() {
        let key = "AIzaSyTest-0123456789_abcdefghijklmnop";
        let other = "AIzaSyOther0123456789abcdefghijklmnopq";
        let s = scrub(
            key,
            &format!("Consumer 'api_key:{key}' suspended; also {other}."),
        );
        assert!(!s.contains("AIza"), "{s}");
        assert_eq!(s.matches("[REDACTED]").count(), 2);
        assert_eq!(scrub(key, "AIza is a prefix"), "AIza is a prefix");
        assert!(scrub(key, &"é".repeat(5000)).chars().count() < 700);
    }

    #[test]
    fn only_loopback_may_replace_the_api_root() {
        assert!(ApiClient::loopback("http://127.0.0.1:8080", "k").is_ok());
        for bad in [
            "http://evil.example",
            "https://127.0.0.1:1",
            "http://127.0.0.1:80@evil.example",
            "http://127.0.0.1:80/x",
            "http://localhost:1",
        ] {
            assert!(ApiClient::loopback(bad, "k").is_err(), "{bad}");
        }
    }

    #[test]
    fn hosts_are_read_strictly() {
        assert_eq!(
            host_of("https://storage.googleapis.com/x"),
            Some("storage.googleapis.com")
        );
        assert_eq!(host_of("http://storage.googleapis.com/x"), None);
        assert_eq!(host_of("https://a.googleapis.com@evil.example/x"), None);
        assert!(
            !host_of("https://evilgoogleapis.com/")
                .unwrap()
                .ends_with(".googleapis.com")
        );
    }
}
