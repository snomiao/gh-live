//! `-q/--jq`.
//!
//! Lane F. 0.5.0: a stub that always returns `Fallback(Jq)`, so `-q` passes through to gh (byte parity with gojq is
//! unproven). 0.5.1 fills in a strict subset evaluator with a golden corpus (feature `JqSubset`).

use crate::compat::types::{Fallback, Reason, Res};

/// Apply a jq expression to JSON text. 0.5.0: always `Fallback(Jq)`.
pub fn run(expr: &str, json: &str) -> Res<String> {
    let _ = (expr, json);
    Err(Fallback(Reason::Jq))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jq_is_not_served_in_0_5_0() {
        assert_eq!(run(".[]", "[]"), Err(Fallback(Reason::Jq)));
    }
}
