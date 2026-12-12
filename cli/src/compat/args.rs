//! Strict flag-table argv parser.
//!
//! Lane B. `FlagSpec { long, short, takes_value, repeatable }` and `parse(spec, argv) -> Res<Raw>`. It follows
//! pflag (what gh's cobra uses): `-L30`, `-L 30`, `-L=30`, `--limit=30`, `--limit 30`, bundled shorts (`-sopen`,
//! `-ab`), `--` and positionals anywhere. A value flag takes the next argument whatever it looks like. An unknown
//! flag, a missing value, or `--switch=value` is `Fallback(Flag)`, so gh handles anything unusual itself.
//! The fallback reason carries only the flag name as typed (never an `=value` part), so a trace cannot leak it.

use super::types::{Fallback, Raw, Reason, Res};

/// One accepted flag. Produced by each command's static table, consumed by `parse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagSpec {
    /// Long name without dashes (`limit`).
    pub long: &'static str,
    /// Short name (`L`).
    pub short: Option<char>,
    pub takes_value: bool,
    /// May be given more than once (values are all kept in `Raw.values`).
    pub repeatable: bool,
}

/// `-R/--repo OWNER/REPO`, the only global flag.
pub const REPO: FlagSpec = FlagSpec { long: "repo", short: Some('R'), takes_value: true, repeatable: false };
/// `--json f1,f2`. Repeatable on purpose: gh accumulates `--json a --json b`, so `Parsed::from_raw` sees every
/// value and hands a repeated flag to gh instead of serving only the last one.
pub const JSON: FlagSpec = FlagSpec { long: "json", short: None, takes_value: true, repeatable: true };
/// `-L/--limit N`.
pub const LIMIT: FlagSpec = FlagSpec { long: "limit", short: Some('L'), takes_value: true, repeatable: false };

fn bad(flag: impl Into<String>) -> Fallback {
    Fallback(Reason::Flag(flag.into()))
}

/// Parse `argv` (what follows the subcommand) against `spec`.
pub fn parse(spec: &[FlagSpec], argv: &[String]) -> Res<Raw> {
    let mut raw = Raw::default();
    let mut i = 0;
    let mut only_positionals = false;
    while i < argv.len() {
        let arg = argv[i].as_str();
        i += 1;
        if only_positionals || arg == "-" || !arg.starts_with('-') {
            raw.positionals.push(arg.to_string());
        } else if arg == "--" {
            only_positionals = true;
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            let flag = spec.iter().find(|f| f.long == name).ok_or_else(|| bad(format!("--{name}")))?;
            if flag.takes_value {
                let value = match inline {
                    Some(v) => v.to_string(),
                    None => {
                        let v = argv.get(i).ok_or_else(|| bad(format!("--{name}")))?;
                        i += 1;
                        v.clone()
                    }
                };
                put_value(&mut raw, flag, value)?;
            } else {
                if inline.is_some() { return Err(bad(format!("--{name}"))); }
                raw.switches.insert(flag.long.to_string());
            }
        } else {
            // One or more bundled short flags: -a, -ab, -L30, -L=30, -sopen.
            let shorts = &arg[1..];
            for (at, c) in shorts.char_indices() {
                let flag = spec.iter().find(|f| f.short == Some(c)).ok_or_else(|| bad(format!("-{c}")))?;
                if !flag.takes_value {
                    raw.switches.insert(flag.long.to_string());
                    continue;
                }
                let rest = &shorts[at + c.len_utf8()..];
                let value = if rest.is_empty() {
                    let v = argv.get(i).ok_or_else(|| bad(format!("-{c}")))?;
                    i += 1;
                    v.clone()
                } else {
                    rest.strip_prefix('=').unwrap_or(rest).to_string()
                };
                put_value(&mut raw, flag, value)?;
                break;
            }
        }
    }
    Ok(raw)
}

fn put_value(raw: &mut Raw, flag: &FlagSpec, value: String) -> Res<()> {
    let slot = raw.values.entry(flag.long.to_string()).or_default();
    if !flag.repeatable { slot.clear(); }
    slot.push(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &[FlagSpec] = &[
        REPO, JSON, LIMIT,
        FlagSpec { long: "state", short: Some('s'), takes_value: true, repeatable: false },
        FlagSpec { long: "label", short: Some('l'), takes_value: true, repeatable: true },
        FlagSpec { long: "draft", short: Some('d'), takes_value: false, repeatable: false },
        FlagSpec { long: "verbose", short: Some('v'), takes_value: false, repeatable: false },
        FlagSpec { long: "follow", short: None, takes_value: false, repeatable: false },
    ];

    fn argv(s: &str) -> Vec<String> { s.split_whitespace().map(str::to_string).collect() }

    fn ok(s: &str) -> Raw { parse(SPEC, &argv(s)).unwrap() }

    fn flag_err(s: &str) -> String {
        match parse(SPEC, &argv(s)) {
            Err(Fallback(Reason::Flag(f))) => f,
            other => panic!("{s}: expected a flag fallback, got {other:?}"),
        }
    }

    #[test]
    fn limit_spellings_are_equal() {
        for s in ["-L30", "-L 30", "-L=30", "--limit=30", "--limit 30"] {
            assert_eq!(ok(s).value("limit"), Some("30"), "{s}");
        }
    }

    #[test]
    fn short_values_and_bundles() {
        let r = ok("-sopen");
        assert_eq!(r.value("state"), Some("open"));
        let r = ok("-dvL5");
        assert!(r.has("draft") && r.has("verbose"));
        assert_eq!(r.value("limit"), Some("5"));
        let r = ok("-dv -s closed");
        assert!(r.has("draft") && r.has("verbose"));
        assert_eq!(r.value("state"), Some("closed"));
        // A value flag swallows the rest of the bundle, as in pflag.
        assert_eq!(ok("-sdv").value("state"), Some("dv"));
    }

    #[test]
    fn repo_before_and_after_positionals() {
        let r = ok("-R a/b 12");
        assert_eq!((r.repo_flag(), r.positionals.as_slice()), (Some("a/b"), &["12".to_string()][..]));
        let r = ok("12 -R a/b");
        assert_eq!((r.repo_flag(), r.positionals.as_slice()), (Some("a/b"), &["12".to_string()][..]));
        assert_eq!(ok("--repo=a/b").repo_flag(), Some("a/b"));
        assert_eq!(ok("-Ra/b").repo_flag(), Some("a/b"));
    }

    #[test]
    fn double_dash_ends_flags() {
        let r = ok("-L 3 -- -L --json x");
        assert_eq!(r.value("limit"), Some("3"));
        assert_eq!(r.positionals, ["-L", "--json", "x"]);
        assert!(r.value("json").is_none());
    }

    #[test]
    fn a_lone_dash_is_a_positional() {
        assert_eq!(ok("-").positionals, ["-"]);
    }

    #[test]
    fn value_flags_take_the_next_argument_whatever_it_is() {
        assert_eq!(ok("-s --json").value("state"), Some("--json"));
        assert_eq!(ok("--limit -5").value("limit"), Some("-5"));
    }

    #[test]
    fn repeatable_keeps_all_and_others_keep_the_last_only() {
        let r = ok("-l a -l b --label=c");
        assert_eq!(r.all("label"), ["a", "b", "c"]);
        let r = ok("-s open -s closed");
        assert_eq!(r.all("state"), ["closed"]);
    }

    #[test]
    fn json_and_follow() {
        let r = ok("--json number,title --follow");
        assert_eq!(r.value("json"), Some("number,title"));
        assert!(r.has("follow"));
    }

    #[test]
    fn unknown_flags_fall_back() {
        assert_eq!(flag_err("--bogus"), "--bogus");
        assert_eq!(flag_err("-Z"), "-Z");
        assert_eq!(flag_err("-dZ"), "-Z");
        assert_eq!(flag_err("-q .x"), "-q");
        assert_eq!(flag_err("--jq .x"), "--jq");
        assert_eq!(flag_err("-w"), "-w");
    }

    #[test]
    fn the_reason_never_carries_a_value() {
        assert_eq!(flag_err("--bogus=sekret-value"), "--bogus");
        assert_eq!(flag_err("--draft=true"), "--draft");
    }

    #[test]
    fn missing_values_fall_back() {
        assert_eq!(flag_err("-L"), "-L");
        assert_eq!(flag_err("--json"), "--json");
        assert_eq!(flag_err("-d -R"), "-R");
    }

    #[test]
    fn an_empty_inline_value_is_kept_for_the_command_to_judge() {
        assert_eq!(ok("--json=").value("json"), Some(""));
    }

    #[test]
    fn long_names_are_exact() {
        assert_eq!(flag_err("--lim 3"), "--lim");
        assert_eq!(flag_err("--Limit 3"), "--Limit");
    }

    #[test]
    fn parsed_from_raw_works_on_the_output() {
        let p = crate::compat::types::Parsed::from_raw(ok("-L30 --json number --follow 7")).unwrap();
        assert_eq!((p.limit, p.id()), (Some(30), Some("7")));
        assert!(p.follow.is_some());
        assert!(crate::compat::types::Parsed::from_raw(ok("-Lx")).is_err());
    }
}
