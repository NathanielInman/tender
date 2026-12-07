//! Running a paid command again under `broker exec`, which supplies the API key.

use anyhow::{Context, Result, bail};
use std::process::Command;

pub fn has_key() -> bool {
    std::env::var("NANO_BANANA_API_KEY").is_ok_and(|k| !k.trim().is_empty())
}

pub fn is_wrapped() -> bool {
    std::env::var_os("TENDER_BROKER_WRAPPED").is_some()
}

/// Returns `None` when the key is already here. Otherwise runs `args` under broker.
pub fn run_with_broker(args: &[String], reason: &str) -> Result<Option<i32>> {
    if has_key() {
        return Ok(None);
    }
    if is_wrapped() {
        bail!("NANO_BANANA_API_KEY is missing even inside broker exec");
    }
    let exe = std::env::current_exe().context("locating tender executable")?;
    let mut cmd = Command::new("broker");
    cmd.args([
        "exec",
        "--request",
        "--reason",
        reason,
        "NANO_BANANA_API_KEY",
        "--",
    ])
    .arg(exe)
    .args(args)
    .env("TENDER_BROKER_WRAPPED", "1");
    // Become broker, so a signal meant to stop this command reaches the call it is making.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        Err(err).context("running `broker exec` for NANO_BANANA_API_KEY")
    }
    #[cfg(not(unix))]
    {
        let status = cmd
            .status()
            .context("running `broker exec` for NANO_BANANA_API_KEY")?;
        Ok(Some(status.code().unwrap_or(1)))
    }
}

/// Names broker keeps, each with whether a grant is live right now.
pub fn secrets() -> Result<Vec<(String, bool)>> {
    let out = Command::new("broker")
        .args(["ls", "--json"])
        .stdin(std::process::Stdio::null())
        .output()
        .context("broker is not available")?;
    if !out.status.success() {
        bail!("`broker ls --json` exited with {}", out.status);
    }
    let list: Vec<serde_json::Value> =
        serde_json::from_slice(&out.stdout).context("reading `broker ls --json`")?;
    Ok(list
        .iter()
        .filter_map(|v| {
            let name = v.get("name")?.as_str()?.to_string();
            let open = v.get("tier").and_then(|t| t.as_str()) == Some("public");
            let granted = v.get("granted").and_then(|g| g.as_bool()).unwrap_or(false);
            Some((name, open || granted))
        })
        .collect())
}

/// Become `broker exec <keys> -- tender <args>`. With `request`, broker asks for missing grants
/// in a desktop window; without it, a key with no live grant makes broker fail.
pub fn exec_with_keys(keys: &[&str], args: &[String], reason: &str, request: bool) -> Result<i32> {
    if is_wrapped() {
        bail!("{} missing even inside broker exec", keys.join(", "));
    }
    let exe = std::env::current_exe().context("locating tender executable")?;
    let mut cmd = Command::new("broker");
    cmd.arg("exec");
    if request {
        cmd.args(["--request", "--reason", reason]);
    }
    cmd.args(keys)
        .arg("--")
        .arg(exe)
        .args(args)
        .env("TENDER_BROKER_WRAPPED", "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        Err(err).context("running `broker exec`")
    }
    #[cfg(not(unix))]
    {
        let status = cmd.status().context("running `broker exec`")?;
        Ok(status.code().unwrap_or(1))
    }
}
