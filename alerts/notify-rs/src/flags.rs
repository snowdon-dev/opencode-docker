//! A minimal single-dash flag set: `-session ID`, `-name=value` and
//! `--name` all parse the same way, the first positional argument ends the
//! flag section, and repeating a flag takes the last value.
//!
//! Written by hand rather than pulled from `clap` because the wire
//! protocol is one token per value with single dashes only; the parser is
//! a few dozen lines and staying small keeps the help text and real
//! behaviour from drifting apart.

use std::borrow::Cow;
use std::collections::BTreeMap;

pub struct Parsed {
    values: BTreeMap<String, String>,
    pub args: Vec<String>,
}

impl Parsed {
    /// The flag's value, or the caller-supplied default when unset.
    pub fn flag<'a>(&'a self, name: &str, default: &'a str) -> Cow<'a, str> {
        self.values
            .get(name)
            .map(|v| v.as_str().into())
            .unwrap_or_else(|| default.into())
    }
}

pub fn parse(known: &[&str], args: &[String]) -> anyhow::Result<Parsed> {
    let mut values = BTreeMap::new();
    let mut rest = args;
    while let Some(arg) = rest.first() {
        if arg.as_str() == "-" || !arg.starts_with('-') {
            break; // start of the positional arguments
        }
        rest = &rest[1..];
        let body = arg.trim_start_matches('-');
        if body.is_empty() {
            anyhow::bail!("flag provided but not defined: {arg}");
        }
        let (name, inline_value) = match body.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (body.to_string(), None),
        };
        if !known.contains(&name.as_str()) {
            anyhow::bail!("flag provided but not defined: -{name}");
        }
        let value = match inline_value {
            Some(v) => v,
            None => {
                let Some(v) = rest.first() else {
                    anyhow::bail!("flag needs an argument: -{name}");
                };
                rest = &rest[1..];
                v.clone()
            }
        };
        // Repeated flags are legal; last value wins so callers can prefix a
        // default and override it.
        values.insert(name, value);
    }
    Ok(Parsed {
        values,
        args: rest.to_vec(),
    })
}
