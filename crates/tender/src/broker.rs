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
