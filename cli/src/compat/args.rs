//! Strict flag-table argv parser.
//!
//! Lane B. `FlagSpec { long, short, takes_value, repeatable }` and `parse(spec, argv) -> Res<Raw>`. Must handle
//! `-L30`, `-L 30`, `--limit=30`, bundled shorts, `--` and positional args. An unknown flag is `Fallback(Flag)`.
//! The skeleton has the table types and the three flags every command shares; `parse` is a stub that always
//! returns `Fallback(Flag)`, so commands built on it fall back to gh until this lane lands.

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
/// `--json f1,f2`.
pub const JSON: FlagSpec = FlagSpec { long: "json", short: None, takes_value: true, repeatable: false };
/// `-L/--limit N`.
pub const LIMIT: FlagSpec = FlagSpec { long: "limit", short: Some('L'), takes_value: true, repeatable: false };

/// Parse `argv` (what follows the subcommand) against `spec`. Skeleton stub: always `Fallback(Flag)`.
pub fn parse(spec: &[FlagSpec], argv: &[String]) -> Res<Raw> {
    let _ = spec;
    Err(Fallback(Reason::Flag(argv.first().cloned().unwrap_or_default())))
}
