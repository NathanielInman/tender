//! Strict argument parsing. The callers are scripts and agents, so anything unexpected is an
//! error: a swallowed `--dry-run` spends real money.

use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use tender_core::error::{Kind, coded};

pub struct Spec {
    pub cmd: &'static str,
    /// Options that take a value, each with its aliases. The first spelling is its name.
    pub values: &'static [&'static [&'static str]],
    /// Names of value options that may be given more than once.
    pub repeatable: &'static [&'static str],
    pub flags: &'static [&'static str],
    pub max_positional: usize,
}

#[derive(Debug, Default)]
pub struct Parsed {
    values: BTreeMap<&'static str, Vec<String>>,
    flags: BTreeSet<&'static str>,
    pub positional: Vec<String>,
}

pub fn usage(msg: impl Into<String>) -> anyhow::Error {
    coded(Kind::Usage, msg)
}

impl Spec {
    pub fn parse(&self, args: &[String]) -> Result<Parsed> {
        let cmd = self.cmd;
        let mut out = Parsed::default();
        let mut only_positional = false;
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            if only_positional || arg == "-" || !arg.starts_with('-') {
                if out.positional.len() == self.max_positional {
                    return Err(usage(format!(
                        "unexpected argument `{arg}` for `tender {cmd}`"
                    )));
                }
                out.positional.push(arg.clone());
                continue;
            }
            if arg == "--" {
                only_positional = true;
                continue;
            }
            if let Some(flag) = self.flags.iter().find(|f| *f == arg) {
                out.flags.insert(flag);
                continue;
            }
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (arg.as_str(), None),
            };
            let Some(group) = self.values.iter().find(|g| g.contains(&name)) else {
                return Err(usage(format!(
                    "unknown option `{arg}` for `tender {cmd}` (`tender --help` lists them)"
                )));
            };
            let key = group[0];
            let value = match inline {
                Some(v) => v,
                None => {
                    let v = it
                        .next()
                        .ok_or_else(|| usage(format!("missing value for `{name}`")))?;
                    if v.starts_with('-') && v.len() > 1 {
                        return Err(usage(format!(
                            "`{name}` needs a value but is followed by `{v}` (write `{name}={v}` if that is the value)"
                        )));
                    }
                    v.clone()
                }
            };
            if value.trim().is_empty() {
                return Err(usage(format!("`{name}` has an empty value")));
            }
            let slot = out.values.entry(key).or_default();
            if !slot.is_empty() && !self.repeatable.contains(&key) {
                return Err(usage(format!("`{name}` is given more than once")));
            }
            slot.push(value);
        }
        Ok(out)
    }
}

impl Parsed {
    pub fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|v| v.first())
            .map(String::as_str)
    }

    pub fn all(&self, name: &str) -> &[String] {
        self.values.get(name).map(Vec::as_slice).unwrap_or_default()
    }

    pub fn number<T: std::str::FromStr>(&self, name: &str) -> Result<Option<T>> {
        self.value(name)
            .map(|raw| {
                raw.parse()
                    .map_err(|_| usage(format!("`{name}` is not a number: `{raw}`")))
            })
            .transpose()
    }
}

/// For commands that take nothing.
pub fn none(cmd: &'static str, args: &[String]) -> Result<()> {
    Spec {
        cmd,
        values: &[],
        repeatable: &[],
        flags: &[],
        max_positional: 0,
    }
    .parse(args)
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: Spec = Spec {
        cmd: "x",
        values: &[&["--prompt", "-p"], &["--tag"], &["--ref"]],
        repeatable: &["--ref"],
        flags: &["--dry-run"],
        max_positional: 1,
    };

    fn parse(args: &[&str]) -> Result<Parsed> {
        SPEC.parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn reads_values_flags_and_positionals() {
        let p = parse(&[
            "-p",
            "a lamp",
            "--tag=x",
            "--ref",
            "1",
            "--ref",
            "2",
            "--dry-run",
            "pos",
        ])
        .unwrap();
        assert_eq!(p.value("--prompt"), Some("a lamp"));
        assert_eq!(p.value("--tag"), Some("x"));
        assert_eq!(p.all("--ref"), ["1", "2"]);
        assert!(p.flag("--dry-run"));
        assert_eq!(p.positional, ["pos"]);
        assert_eq!(
            parse(&["--prompt=--x"]).unwrap().value("--prompt"),
            Some("--x")
        );
        assert_eq!(parse(&["--", "--x"]).unwrap().positional, ["--x"]);
        assert_eq!(parse(&["-"]).unwrap().positional, ["-"]);
    }

    #[test]
    fn anything_unexpected_is_a_usage_error() {
        for bad in [
            &["--tag", "--dry-run"][..],
            &["--tag"],
            &["--tag="],
            &["--tag", ""],
            &["--tag", "a", "--tag", "b"],
            &["a", "b"],
            &["--nope"],
            &["--dry-run=1"],
            &["-5"],
        ] {
            let err = parse(bad).expect_err(&format!("accepted {bad:?}"));
            assert_eq!(tender_core::error::exit_code(&err), 2, "{bad:?}");
        }
    }
}
