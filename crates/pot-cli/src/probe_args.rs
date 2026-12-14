//! Shared argument parsing for the CLI subcommands.
//!
//! Deliberately hand-rolled (no clap) so the binary stays dependency-light
//! and the flag names can match PotMPV's documented switches exactly.

/// Flags that never take a value. Without this list `--shuffle b.mkv`
/// would swallow the filename as the flag's value.
const BOOLEAN_FLAGS: &[&str] = &[
    "shuffle",
    "no-audio",
    "no-sub",
    "quiet",
    "dry-run",
    "gui",
    "mute",
    "fullscreen",
    "no-sub-auto",
    "no-resume",
];

/// Does `s` look like a negative number rather than a flag? `-5` must be
/// consumed as the previous flag's value; `--foo` must not be.
fn looks_like_negative_number(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// A small positional + flag extractor.
pub struct Args {
    positional: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

impl Args {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut positional = Vec::new();
        let mut flags = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if let Some(name) = a.strip_prefix("--") {
                // `--key value` or bare `--key`.
                let (key, inline) = match name.split_once('=') {
                    Some((k, v)) => (k.to_string(), Some(v.to_string())),
                    None => (name.to_string(), None),
                };
                let value = match inline {
                    Some(v) => Some(v),
                    None if BOOLEAN_FLAGS.contains(&key.as_str()) => None,
                    None => {
                        let next = args.get(i + 1);
                        match next {
                            Some(n) if !n.starts_with('-') || looks_like_negative_number(n) => {
                                i += 1;
                                Some(n.clone())
                            }
                            _ => None,
                        }
                    }
                };
                flags.push((key, value));
            } else {
                positional.push(a.clone());
            }
            i += 1;
        }
        Ok(Self { positional, flags })
    }

    pub fn positional(&self) -> &[String] {
        &self.positional
    }

    /// Flag presence regardless of value.
    pub fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == name)
    }

    /// Flag value, or `None`.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.as_deref())
    }

    /// Numeric flag with fallback.
    pub fn parse_or<T: std::str::FromStr>(&self, name: &str, default: T) -> Result<T, String> {
        match self.value(name) {
            None => Ok(default),
            Some(v) => v
                .parse::<T>()
                .map_err(|_| format!("invalid value for --{name}: `{v}`")),
        }
    }

    /// Reject unknown flags so typos do not silently do nothing.
    pub fn reject_unknown(&self, known: &[&str]) -> Result<(), String> {
        for (k, _) in &self.flags {
            if !known.contains(&k.as_str()) {
                return Err(format!("unknown option `--{k}`"));
            }
        }
        Ok(())
    }
}

/// Split `WxH` into dimensions.
pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let (w, h) = s
        .split_once(['x', 'X', ','])
        .ok_or_else(|| format!("expected WxH, got `{s}`"))?;
    let w = w
        .trim()
        .parse()
        .map_err(|_| format!("invalid width in `{s}`"))?;
    let h = h
        .trim()
        .parse()
        .map_err(|_| format!("invalid height in `{s}`"))?;
    Ok((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn separates_positionals_and_flags() {
        let a = Args::parse(&v(&["a.mkv", "--crf", "20", "--shuffle", "b.mkv"])).unwrap();
        assert_eq!(a.positional(), ["a.mkv", "b.mkv"]);
        assert_eq!(a.value("crf"), Some("20"));
        assert!(a.has("shuffle"));
        assert_eq!(a.value("shuffle"), None, "bare flag has no value");
    }

    #[test]
    fn equals_form_works() {
        let a = Args::parse(&v(&["--speed=1.5"])).unwrap();
        assert_eq!(a.value("speed"), Some("1.5"));
    }

    #[test]
    fn negative_numbers_are_values_not_flags() {
        // `-5` starts with a single dash, so it is already positional; this
        // guards the `--` case used for relative seeks.
        let a = Args::parse(&v(&["--offset", "-5"])).unwrap();
        assert_eq!(a.value("offset"), Some("-5"));
    }

    #[test]
    fn unknown_flags_are_rejected() {
        let a = Args::parse(&v(&["--craf", "20"])).unwrap();
        let err = a.reject_unknown(&["crf"]).unwrap_err();
        assert!(err.contains("--craf"), "{err}");
    }

    #[test]
    fn parse_or_falls_back_and_reports_bad_values() {
        let a = Args::parse(&v(&[])).unwrap();
        assert_eq!(a.parse_or("crf", 23u32).unwrap(), 23);
        let b = Args::parse(&v(&["--crf", "abc"])).unwrap();
        assert!(b.parse_or("crf", 23u32).is_err());
    }

    #[test]
    fn size_parses_wxh() {
        assert_eq!(parse_size("1280x720").unwrap(), (1280, 720));
        assert!(parse_size("1280").is_err());
        assert!(parse_size("axb").is_err());
    }
}
