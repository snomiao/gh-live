//! gh's response sanitizer, ported so JSON bodies read the same bytes gh reads.
//!
//! go-gh (`pkg/api/http_client.go`, v2.16.1, used by gh 2.102.0) wraps every `*/json` response body in
//! `asciisanitizer.Sanitizer{JSON: true}` before anything parses it. It rewrites C0 and C1 control characters, both
//! raw and as the six-byte JSON escapes `\u00XX`, into caret notation (`^@`, `^[`, ...), so `gh pr list --json body`
//! prints `^[` where the API sent `\u001b`. It works on the text, not on the JSON structure, so it also rewrites
//! a literal backslash followed by `u001b` (the API sends `\\u001b`) and compensates with an extra backslash. We port
//! the algorithm byte for byte (github.com/cli/go-gh, MIT, Copyright (c) 2021 GitHub Inc.) because parity means the
//! same output for the same data, including this quirk.

/// `\t`, `\n`, `\v` and `\r` are the only C0 characters left alone.
fn caret(code: u32) -> Option<&'static str> {
    const C0: [&str; 32] = [
        "^@", "^A", "^B", "^C", "^D", "^E", "^F", "^G", "^H", "", "", "", "^L", "", "^N", "^O", "^P", "^Q", "^R", "^S",
        "^T", "^U", "^V", "^W", "^X", "^Y", "^Z", "^[", "^\\\\", "^]", "^^", "^_",
    ];
    const C1: [&str; 32] = [
        "^@", "^A", "^B", "^C", "^D", "^E", "^F", "^G", "^H", "^I", "^J", "^K", "^L", "^M", "^N", "^O", "^P", "^Q", "^R",
        "^S", "^T", "^U", "^V", "^W", "^X", "^Y", "^Z", "^[", "^\\\\", "^]", "^^", "^_",
    ];
    // Note `^\\`: go-gh writes it as a raw string, so the replacement is a caret and two backslashes.
    let s = match code {
        0..=31 => C0[code as usize],
        128..=159 => C1[(code - 128) as usize],
        _ => return None,
    };
    if s.is_empty() { None } else { Some(s) }
}

/// The `\u00XX` escape at the start of `w` (exactly six bytes) as its caret replacement.
fn caret_json(w: &[u8]) -> Option<&'static str> {
    if w.len() != 6 || !w.starts_with(b"\\u00") {
        return None;
    }
    let hex = std::str::from_utf8(&w[4..]).ok()?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    caret(u32::from_str_radix(hex, 16).ok()?)
}

/// `Sanitizer{JSON: true}` over a whole body (the Go version streams, with the same result at EOF).
pub fn sanitize_json(body: &str) -> String {
    if !body.bytes().any(|b| b == b'\\' || b < 0x20 || b == 0xC2) {
        return body.to_string();
    }
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut add_escape = false;
    let mut i = 0;
    while i < bytes.len() {
        let Some(ch) = body[i..].chars().next() else { break };
        let size = ch.len_utf8();
        if ch.is_control() {
            if let Some(repl) = caret(ch as u32) {
                out.push_str(repl);
                i += size;
                continue;
            }
        }
        if bytes.len() - i >= 6 {
            if let Some(repl) = caret_json(&bytes[i..i + 6]) {
                if add_escape {
                    out.push('\\');
                    add_escape = false;
                }
                out.push_str(repl);
                i += 6;
                continue;
            }
        }
        out.push(ch);
        i += size;
        add_escape = if ch == '\\' { !add_escape } else { false };
    }
    out
}

/// gh sanitizes bodies whose `Content-Type` matches `[/+]json($|;)`.
pub fn is_json_content_type(ct: &str) -> bool {
    let ct = ct.trim();
    ct.match_indices(['/', '+']).any(|(i, _)| {
        let rest = &ct[i + 1..];
        rest.strip_prefix("json").is_some_and(|r| r.is_empty() || r.starts_with(';'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escapes_of_control_characters_become_caret_notation() {
        assert_eq!(sanitize_json(r#"{"a":"x\u001by\u0000z"}"#), r#"{"a":"x^[y^@z"}"#);
        assert_eq!(sanitize_json(r#""\u001B\u009b\u0085""#), r#""^[^[^E""#);
        // tab, newline, vertical tab and carriage return stay escaped
        assert_eq!(sanitize_json(r#""\u0009\u000a\u000b\u000d\u000c""#), r#""\u0009\u000a\u000b\u000d^L""#);
        assert_eq!(sanitize_json(r#""\u001c""#), r#""^\\""#);
    }

    #[test]
    fn an_escaped_backslash_before_the_text_gets_one_more_backslash() {
        // `\\u0000` is a backslash followed by the text u0000; go-gh still rewrites it (and keeps the JSON valid).
        // This is what gh prints for the jq issue about `\u0000` (gh-live parity run, jqlang/jq issue list).
        assert_eq!(sanitize_json(r#""a\\u0000b""#), r#""a\\^@b""#);
        // three backslashes: the escaped pair, then a real escape
        assert_eq!(sanitize_json(r#""a\\\u0000b""#), r#""a\\^@b""#);
        assert_eq!(sanitize_json(r#""a\\u0041b""#), r#""a\\u0041b""#);
    }

    #[test]
    fn raw_control_characters_are_replaced_too() {
        assert_eq!(sanitize_json("a\u{1b}[0m\u{85}\n\t"), "a^[[0m^E\n\t");
        assert_eq!(sanitize_json("\u{7f} \u{fffd} é"), "\u{7f} \u{fffd} é");
    }

    #[test]
    fn ordinary_bodies_are_returned_as_they_are() {
        let s = r#"{"data":{"x":"héllo \"q\" \\ é  "}}"#;
        assert_eq!(sanitize_json(s), s);
    }

    #[test]
    fn content_types_match_like_gh() {
        for ct in ["application/json", "application/json; charset=utf-8", "application/vnd.github+json", "text/json;x"] {
            assert!(is_json_content_type(ct), "{ct}");
        }
        for ct in ["text/plain", "application/jsonx", "application/octet-stream", ""] {
            assert!(!is_json_content_type(ct), "{ct}");
        }
    }
}
