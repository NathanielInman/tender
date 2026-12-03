//! Errors that carry an exit code, so an unattended caller can tell "nothing was bought"
//! from "it was bought and something else went wrong".

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Bad arguments. Nothing was bought.
    Usage = 2,
    /// Money was spent, but at least one image was refused or not saved.
    Partial = 3,
    /// The request may have been billed. A blind retry could pay twice.
    Unknown = 4,
    /// Tender refused before sending anything: locked, capped, 402, or quota guard.
    Refused = 5,
    /// HTTP 429. Nothing was bought.
    RateLimited = 6,
}

#[derive(Debug, Clone)]
pub struct Coded {
    pub kind: Kind,
    pub msg: String,
}

impl fmt::Display for Coded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Coded {}

pub fn coded(kind: Kind, msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Coded {
        kind,
        msg: msg.into(),
    })
}

pub fn kind_of(err: &anyhow::Error) -> Option<Kind> {
    err.downcast_ref::<Coded>().map(|c| c.kind)
}

/// Process exit code for an error (`1` when it carries none).
pub fn exit_code(err: &anyhow::Error) -> i32 {
    kind_of(err).map_or(1, |k| k as i32)
}
