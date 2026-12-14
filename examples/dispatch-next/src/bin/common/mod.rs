use std::{collections::BTreeMap, str::FromStr};

use cadre::{Error, Result};

pub fn options(usage: &str, allowed: &[&str]) -> Result<Option<BTreeMap<String, String>>> {
    let mut args = std::env::args().skip(1).peekable();
    if matches!(args.peek().map(String::as_str), Some("--help" | "-h")) {
        println!("Usage: {usage}");
        return Ok(None);
    }

    let mut options = BTreeMap::new();
    while let Some(argument) = args.next() {
        let (flag, inline_value) = match argument.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (argument.as_str(), None),
        };
        if !allowed.contains(&flag) || options.contains_key(flag) {
            return Err(Error::msg(format!(
                "unexpected argument {flag}; usage: {usage}"
            )));
        }
        let value = inline_value
            .or_else(|| args.next_if(|value| !value.starts_with("--")))
            .ok_or_else(|| Error::msg(format!("missing value for {flag}")))?;
        options.insert(flag.to_owned(), value);
    }
    Ok(Some(options))
}

pub fn value<T: FromStr>(
    options: &BTreeMap<String, String>,
    flag: &str,
    default: Option<T>,
) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    match options.get(flag) {
        Some(value) => value
            .parse()
            .map_err(|error| Error::msg(format!("invalid {flag}: {error}"))),
        None => default.ok_or_else(|| Error::msg(format!("missing {flag}"))),
    }
}
