//! Takes secrets out of text before kitchn writes it to a file or shows it.
//!
//! [`redact`] is the one filter every log line, record and excerpt passes
//! through. It replaces what looks like a credential with [`REDACTED`] and
//! leaves the rest alone:
//!
//! - URLs: the userinfo (`user:pass@`), the query string and the fragment.
//! - Tokens by their prefix: GitHub (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`,
//!   `github_pat_`), GitLab (`glpat-`), Anthropic and `OpenAI` (`sk-…`), AWS
//!   access key ids (`AKIA…`, `ASIA…`).
//! - `Bearer <token>` and the whole value of an `Authorization:` header.
//! - Private key blocks (`-----BEGIN … PRIVATE KEY-----` to its end).
//! - `key=value`, `key: value` and `--key value` where the key names a token,
//!   secret, password, API key or authorization (`GITHUB_TOKEN=…`,
//!   `"password": "…"`). Plural counts such as `input_tokens` are kept.
//!
//! The filter is byte-safe on UTF-8 (every pattern is ASCII), never splits a
//! JSON escape (a replaced run never holds a backslash or a quote), and is
//! idempotent: redacting twice gives what redacting once gave.

use std::borrow::Cow;

/// What a secret is replaced with.
pub const REDACTED: &str = "[redacted]";

/// Prefixes of tokens issued by code hosts and model providers, with the
/// fewest characters that must follow for the match to count.
const TOKEN_PREFIXES: &[(&str, usize)] = &[
    ("github_pat_", 20),
    ("ghp_", 20),
    ("gho_", 20),
    ("ghu_", 20),
    ("ghs_", 20),
    ("ghr_", 20),
    ("glpat-", 20),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("sk-", 20),
];

/// Words that make a key's value secret, matched without case.
const SECRET_KEYS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api_key",
    "api-key",
    "access_key",
    "private_key",
    "authorization",
    "credential",
    "cookie",
];

/// The shortest run of letters and digits [`opaque_runs`] takes for a key.
const OPAQUE_MIN: usize = 40;

/// The text with every secret [`redact`] knows replaced by [`REDACTED`];
/// borrowed when there was nothing to replace.
#[must_use]
pub fn redact(text: &str) -> Cow<'_, str> {
    let passes: [fn(&str) -> Option<String>; 7] = [
        private_keys,
        urls,
        authorization_headers,
        bearer_tokens,
        prefixed_tokens,
        key_values,
        opaque_runs,
    ];
    let mut out = Cow::Borrowed(text);
    for pass in passes {
        if let Some(changed) = pass(&out) {
            out = Cow::Owned(changed);
        }
    }
    out
}

/// A string's bytes, replaced in the given `(start, end)` ranges, which are
/// sorted and do not overlap; `None` when there are none.
fn splice(text: &str, ranges: &[(usize, usize)]) -> Option<String> {
    if ranges.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for &(start, end) in ranges {
        out.push_str(text.get(at..start)?);
        out.push_str(REDACTED);
        at = end;
    }
    out.push_str(text.get(at..)?);
    Some(out)
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_char(b: u8) -> bool {
    is_word(b) || b == b'-'
}

/// Bytes that end a secret value: whitespace, quotes and the characters that
/// surround a value in text, JSON or a shell line.
fn ends_value(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'"' | b'\'' | b'`' | b'\\' | b'<' | b'>' | b',' | b';' | b'&' | b')' | b']' | b'}'
        )
}

/// Whether `text[at..]` is already the redaction marker.
fn already_redacted(text: &[u8], at: usize) -> bool {
    text.get(at..)
        .is_some_and(|rest| rest.starts_with(REDACTED.as_bytes()))
}

/// The first index at or after `from` where `needle` starts, without case.
fn find_ci(text: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || text.len() < needle.len() {
        return None;
    }
    (from..=text.len() - needle.len()).find(|&i| {
        text.get(i..i + needle.len())
            .is_some_and(|window| window.eq_ignore_ascii_case(needle))
    })
}

fn find(text: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || text.len() < needle.len() {
        return None;
    }
    (from..=text.len() - needle.len()).find(|&i| text.get(i..i + needle.len()) == Some(needle))
}

/// `-----BEGIN … PRIVATE KEY-----` through its `-----END … PRIVATE KEY-----`,
/// or through the end of the text (or of the JSON string) when cut short.
fn private_keys(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(start) = find(bytes, b"-----BEGIN ", from) {
        let header_end = find(bytes, b"-----", start + 11);
        let is_private = header_end
            .and_then(|end| bytes.get(start..end))
            .is_some_and(|header| find(header, b"PRIVATE KEY", 0).is_some());
        let Some(header_end) = header_end.filter(|_| is_private) else {
            from = start + 11;
            continue;
        };
        let end = find(bytes, b"-----END ", header_end + 5)
            .and_then(|end| find(bytes, b"-----", end + 9).map(|close| close + 5))
            .unwrap_or_else(|| {
                (header_end + 5..bytes.len())
                    .find(|&i| bytes.get(i) == Some(&b'"'))
                    .unwrap_or(bytes.len())
            });
        ranges.push((start, end));
        from = end;
    }
    splice(text, &ranges)
}

/// The userinfo, query string and fragment of every `scheme://` URL.
fn urls(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(sep) = find(bytes, b"://", from) {
        from = sep + 3;
        let scheme_start = (0..sep)
            .rev()
            .take_while(|&i| {
                bytes
                    .get(i)
                    .is_some_and(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
            })
            .last();
        if scheme_start.is_none() {
            continue;
        }
        let start = sep + 3;
        let mut end = (start..bytes.len())
            .find(|&i| bytes.get(i).is_some_and(|&b| url_ends(b)))
            .unwrap_or(bytes.len());
        while end > start
            && bytes
                .get(end - 1)
                .is_some_and(|b| matches!(b, b'.' | b',' | b':' | b'!' | b')' | b']' | b'}'))
        {
            end -= 1;
        }
        let host_end = (start..end)
            .find(|&i| matches!(bytes.get(i), Some(b'/' | b'?' | b'#')))
            .unwrap_or(end);
        if let Some(at) = (start..host_end)
            .rev()
            .find(|&i| bytes.get(i) == Some(&b'@'))
            && !already_redacted(bytes, start)
        {
            ranges.push((start, at));
        }
        if let Some(query) = (host_end..end).find(|&i| matches!(bytes.get(i), Some(b'?' | b'#')))
            && query + 1 < end
            && !already_redacted(bytes, query + 1)
        {
            ranges.push((query + 1, end));
        }
        from = end.max(from);
    }
    splice(text, &ranges)
}

fn url_ends(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'`' | b'\\' | b'<' | b'>')
}

/// The value of an `Authorization:` header, to the end of its line.
fn authorization_headers(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(start) = find_ci(bytes, b"authorization:", from) {
        from = start + 14;
        if start > 0 && bytes.get(start - 1).is_some_and(|&b| is_token_char(b)) {
            continue;
        }
        let value = (from..bytes.len())
            .find(|&i| bytes.get(i) != Some(&b' '))
            .unwrap_or(bytes.len());
        let end = (value..bytes.len())
            .find(|&i| matches!(bytes.get(i), Some(b'\n' | b'\r' | b'"' | b'\'' | b'\\')))
            .unwrap_or(bytes.len());
        if end > value && !already_redacted(bytes, value) {
            ranges.push((value, end));
        }
        from = end.max(from);
    }
    splice(text, &ranges)
}

/// The token after `Bearer `.
fn bearer_tokens(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut from = 0;
    while let Some(start) = find_ci(bytes, b"bearer ", from) {
        from = start + 7;
        if start > 0 && bytes.get(start - 1).is_some_and(|&b| is_word(b)) {
            continue;
        }
        let value = (from..bytes.len())
            .find(|&i| bytes.get(i) != Some(&b' '))
            .unwrap_or(bytes.len());
        let end = (value..bytes.len())
            .find(|&i| {
                bytes.get(i).is_none_or(|&b| {
                    !(is_token_char(b) || matches!(b, b'.' | b'~' | b'+' | b'/' | b'='))
                })
            })
            .unwrap_or(bytes.len());
        if end > value && !already_redacted(bytes, value) {
            ranges.push((value, end));
        }
        from = end.max(from);
    }
    splice(text, &ranges)
}

/// Tokens recognised by their issuer's prefix, and AWS access key ids.
fn prefixed_tokens(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || bytes.get(i - 1).is_some_and(|&b| !is_token_char(b));
        if at_boundary && let Some(end) = token_at(bytes, i) {
            ranges.push((i, end));
            i = end;
            continue;
        }
        i += 1;
    }
    splice(text, &ranges)
}

/// The end of the token starting at `i`, if one does.
fn token_at(bytes: &[u8], i: usize) -> Option<usize> {
    let rest = bytes.get(i..)?;
    let run = |from: usize, ok: fn(u8) -> bool| {
        (from..bytes.len())
            .find(|&j| bytes.get(j).is_none_or(|&b| !ok(b)))
            .unwrap_or(bytes.len())
    };
    for &(prefix, min) in TOKEN_PREFIXES {
        if rest.starts_with(prefix.as_bytes()) {
            let body = i + prefix.len();
            let end = run(body, is_token_char);
            if end - body >= min {
                return Some(end);
            }
        }
    }
    if rest.starts_with(b"AKIA") || rest.starts_with(b"ASIA") {
        let end = run(i + 4, |b| b.is_ascii_uppercase() || b.is_ascii_digit());
        let bounded = bytes.get(end).is_none_or(|&b| !is_token_char(b));
        if end - (i + 4) == 16 && bounded {
            return Some(end);
        }
    }
    None
}

/// Values of keys that name a secret: `KEY=value`, `key: value`,
/// `"key": "value"` and `--key value`.
fn key_values(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut from = 0;
    while let Some((word_start, word_end)) = next_secret_word(bytes, from) {
        let is_key_char = |b: u8| is_token_char(b) || b == b'.';
        let key_start = (0..word_start)
            .rev()
            .take_while(|&i| bytes.get(i).is_some_and(|&b| is_key_char(b)))
            .last()
            .unwrap_or(word_start);
        let key_end = (word_end..bytes.len())
            .find(|&i| bytes.get(i).is_none_or(|&b| !is_key_char(b)))
            .unwrap_or(bytes.len());
        from = key_end;
        if let Some(range) = value_after_key(bytes, key_start, key_end)
            && ranges.last().is_none_or(|&(_, end)| end <= range.0)
        {
            ranges.push(range);
            from = range.1;
        }
    }
    splice(text, &ranges)
}

/// The next secret word at or after `from`, unless a plural (`tokens`).
fn next_secret_word(bytes: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut at = from;
    loop {
        let (start, word) = SECRET_KEYS
            .iter()
            .filter_map(|word| find_ci(bytes, word.as_bytes(), at).map(|i| (i, word.len())))
            .min()?;
        let end = start + word;
        // `input_tokens` counts tokens; it holds none.
        let plural = word == "token".len()
            && bytes
                .get(start..end)
                .is_some_and(|w| w.eq_ignore_ascii_case(b"token"))
            && bytes
                .get(end)
                .is_some_and(|b| b.eq_ignore_ascii_case(&b's'));
        if !plural {
            return Some((start, end));
        }
        at = start + 1;
    }
}

/// Long runs of letters, digits, `+`, `=` and `_` mixing upper case, lower
/// case and digits: keys and encoded secrets no pattern names. Commit hashes
/// (lower-case hex) and paths (`/`, `.`, `-` break a run) are kept.
fn opaque_runs(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let in_run = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'=' | b'_');
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes.get(i).is_some_and(|&b| in_run(b)) {
            i += 1;
            continue;
        }
        let end = (i..bytes.len())
            .find(|&j| bytes.get(j).is_none_or(|&b| !in_run(b)))
            .unwrap_or(bytes.len());
        let run = bytes.get(i..end).unwrap_or_default();
        let mixed = run.iter().any(u8::is_ascii_uppercase)
            && run.iter().any(u8::is_ascii_lowercase)
            && run.iter().any(u8::is_ascii_digit);
        // After a backslash the run starts mid-escape (`\n…`): keep the
        // escape's letter so JSON stays whole.
        let start = if i > 0 && bytes.get(i - 1) == Some(&b'\\') {
            i + 1
        } else {
            i
        };
        if end - start >= OPAQUE_MIN && mixed && !already_redacted(bytes, start) {
            ranges.push((start, end));
        }
        i = end;
    }
    splice(text, &ranges)
}

/// How a secret value is quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quote {
    /// Bare: it ends at whitespace or punctuation.
    Bare,
    /// In `"` or `'`: it ends at the same quote, unescaped.
    Plain(u8),
    /// In `\"`, as text quoted inside a JSON string: it ends at the next
    /// `\"`.
    Escaped,
}

/// The quote at `at` and its length: `"`, `'` or `\"`.
fn quote_at(bytes: &[u8], at: usize) -> Option<(Quote, usize)> {
    match bytes.get(at)? {
        q @ (b'"' | b'\'') => Some((Quote::Plain(*q), 1)),
        b'\\' if bytes.get(at + 1) == Some(&b'"') => Some((Quote::Escaped, 2)),
        _ => None,
    }
}

/// The end of a value starting at `at`. A backslash and the character after
/// it are one unit, so an escaped quote never ends a value early and a
/// value never ends inside an escape: no part of the secret is left, and
/// JSON stays whole.
fn value_end(bytes: &[u8], mut at: usize, quote: Quote) -> usize {
    while let Some(&b) = bytes.get(at) {
        if b == b'\n' {
            break;
        }
        if b == b'\\' {
            let next = bytes.get(at + 1).copied();
            match (quote, next) {
                // `\\` is the inner text's own backslash: it escapes the
                // encoded character after it (`\\\"` is a quote in the value).
                (Quote::Escaped, Some(b'\\')) => {
                    at += 2;
                    let escaped = if bytes.get(at) == Some(&b'\\') { 2 } else { 1 };
                    at += escaped;
                    continue;
                }
                (Quote::Escaped, Some(b'"')) | (_, None) => break,
                (Quote::Bare, Some(n)) if n.is_ascii_whitespace() => break,
                (_, Some(_)) => {
                    at += 2;
                    continue;
                }
            }
        }
        let ends = match quote {
            Quote::Plain(q) => b == q,
            Quote::Escaped => false,
            Quote::Bare => ends_value(b) && b != b'\\',
        };
        if ends {
            break;
        }
        at += 1;
    }
    at.min(bytes.len())
}

/// The value that follows a key ending at `key_end`, if there is one.
fn value_after_key(bytes: &[u8], key_start: usize, key_end: usize) -> Option<(usize, usize)> {
    let skip_spaces = |from: usize| {
        (from..bytes.len())
            .find(|&i| !matches!(bytes.get(i), Some(b' ' | b'\t')))
            .unwrap_or(bytes.len())
    };
    let mut at = key_end;
    if let Some((_, len)) = quote_at(bytes, at) {
        at += len;
    }
    at = skip_spaces(at);
    let flag = bytes.get(key_start..key_start + 2) == Some(b"--");
    match bytes.get(at) {
        Some(b'=' | b':') => at = skip_spaces(at + 1),
        Some(_) if flag && at > key_end => {}
        Some(_) | None => return None,
    }
    let quote = match quote_at(bytes, at) {
        Some((quote, len)) => {
            at += len;
            quote
        }
        None => Quote::Bare,
    };
    if already_redacted(bytes, at) {
        return None;
    }
    let end = value_end(bytes, at, quote);
    (end > at).then_some((at, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic secrets: none of them was ever issued.
    const GH: &str = "ghp_0123456789abcdefABCDEF0123456789abcd";
    const GH_PAT: &str = "github_pat_11AAAAAAA0123456789_abcdefghijklmnopqrstuvwxyz";
    const ANTHROPIC: &str = "sk-ant-api03-0123456789abcdefghijklmnopqrstuvwxyz";
    const OPENAI: &str = "sk-proj-0123456789abcdefghijklmnop";

    fn r(text: &str) -> String {
        redact(text).into_owned()
    }

    #[test]
    fn plain_text_is_borrowed_untouched() {
        let text = "cooked issue 12 on main: 3 files, input_tokens=420 é";
        assert!(matches!(redact(text), Cow::Borrowed(_)));
        assert!(matches!(redact(""), Cow::Borrowed("")));
    }

    #[test]
    fn each_token_prefix_is_redacted() {
        for token in [
            GH,
            GH_PAT,
            ANTHROPIC,
            OPENAI,
            "gho_0123456789abcdefABCDEF0123456789abcd",
            "ghs_0123456789abcdefABCDEF0123456789abcd",
            "glpat-0123456789abcdefghij",
            "AKIAABCDEFGHIJKLMNOP",
        ] {
            assert_eq!(
                r(&format!("use {token} now")),
                "use [redacted] now",
                "{token}"
            );
        }
    }

    #[test]
    fn short_or_embedded_prefixes_are_not_tokens() {
        for text in [
            "scikit sk-learn",
            "ghp_short",
            "AKIAABC",
            "AKIAABCDEFGHIJKLMNOPQ",
            "mask-0123456789abcdefghijklmnop",
        ] {
            assert_eq!(r(text), text);
        }
    }

    #[test]
    fn a_credentialed_url_loses_userinfo_query_and_fragment() {
        assert_eq!(
            r("cloning https://x-access-token:s3cr3t@github.com/acme/shop.git."),
            "cloning https://[redacted]@github.com/acme/shop.git."
        );
        assert_eq!(
            r("GET https://api.acme.test/v1/items?key=abc&sig=def#frag done"),
            "GET https://api.acme.test/v1/items?[redacted] done"
        );
        assert_eq!(
            r("see https://github.com/acme/shop/pull/3."),
            "see https://github.com/acme/shop/pull/3."
        );
    }

    #[test]
    fn bearer_and_authorization_headers_are_redacted() {
        assert_eq!(
            r("curl -H 'Authorization: token abc123' x"),
            "curl -H 'Authorization: [redacted]' x"
        );
        assert_eq!(
            r("sent Bearer eyJhbGciOi.payload.sig= ok"),
            "sent Bearer [redacted] ok"
        );
    }

    #[test]
    fn a_private_key_block_is_redacted_whole_or_cut_short() {
        let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk\n-----END OPENSSH PRIVATE KEY-----";
        assert_eq!(r(&format!("a\n{key}\nb")), "a\n[redacted]\nb");
        assert_eq!(
            r("x -----BEGIN RSA PRIVATE KEY-----\nMIIEow"),
            "x [redacted]"
        );
        let cert = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
        assert_eq!(r(cert), cert);
    }

    #[test]
    fn secret_keys_lose_their_values() {
        assert_eq!(
            r("GITHUB_TOKEN=abc123 make"),
            "GITHUB_TOKEN=[redacted] make"
        );
        assert_eq!(
            r(r#"{"password": "hunter2", "user": "acme"}"#),
            r#"{"password": "[redacted]", "user": "acme"}"#
        );
        assert_eq!(r("db_password: 'p w'"), "db_password: '[redacted]'");
        assert_eq!(r("OPENAI_API_KEY=xyz"), "OPENAI_API_KEY=[redacted]");
        assert_eq!(
            r("AWS_SECRET_ACCESS_KEY=abc/def"),
            "AWS_SECRET_ACCESS_KEY=[redacted]"
        );
        assert_eq!(r("gh --token abc x"), "gh --token [redacted] x");
        assert_eq!(r("apikey=ABC;"), "apikey=[redacted];");
    }

    #[test]
    fn counts_and_bare_words_keep_their_values() {
        for text in [
            "input_tokens=4200 output_tokens: 12",
            "the token is missing",
            "token",
            "password=",
        ] {
            assert_eq!(r(text), text);
        }
    }

    #[test]
    fn json_escapes_survive_redaction() {
        let line = r#"{"text":"run GITHUB_TOKEN=abc\"q\" and https://u:p@h/x?y=1\n"}"#;
        let out = r(line);
        assert_eq!(
            out,
            r#"{"text":"run GITHUB_TOKEN=[redacted] and https://[redacted]@h/x?[redacted]\n"}"#
        );
        assert!(serde_json::from_str::<serde_json::Value>(&out).is_ok());
    }

    #[test]
    fn a_value_with_escaped_quotes_is_redacted_whole() {
        for (text, want) in [
            (r#"{"password":"abc\"def"}"#, r#"{"password":"[redacted]"}"#),
            (r#"password="a\"b c" next"#, r#"password="[redacted]" next"#),
            (r#"TOKEN=abc\"def\" next"#, "TOKEN=[redacted] next"),
            (
                r#"{"text":"sent {\"password\": \"ab\\\"cd\"} ok"}"#,
                r#"{"text":"sent {\"password\": \"[redacted]\"} ok"}"#,
            ),
        ] {
            let out = r(text);
            assert_eq!(out, want, "{text}");
            for gone in ["def", "a\\\"b", "cd"] {
                assert!(!out.contains(gone), "{gone} in {out}");
            }
        }
        // A JSON line, its value quoted inside it, stays valid JSON.
        let line = serde_json::json!({ "text": r#"{"api_key": "x\"y\\z"}"# }).to_string();
        let out = r(&line);
        let back: serde_json::Value =
            serde_json::from_str(&out).unwrap_or_else(|e| unreachable!("{e}: {out}"));
        assert_eq!(back["text"], r#"{"api_key": "[redacted]"}"#);
    }

    #[test]
    fn unnamed_opaque_keys_go_and_hashes_and_paths_stay() {
        assert_eq!(
            r("blob Zm9vYmFyYmF6cXV4cXV1eDEyMzQ1Njc4OTAxMjM0NTY3 end"),
            "blob [redacted] end"
        );
        assert_eq!(r("slack xoxb-1234567890-abcdef"), "slack [redacted]");
        assert_eq!(r("aws_access_key=AbC"), "aws_access_key=[redacted]");
        assert_eq!(r("credentials: x"), "credentials: [redacted]");
        for kept in [
            "head 4a49f58e0f3c9d1b2a7e6f5d4c3b2a1908f7e6d5 pushed",
            "/Users/acme/.kitchn-rex/worktrees/shop/Fix-Login-3/target/debug/build",
            "run acme-i1#1766300000123456789",
        ] {
            assert_eq!(r(kept), kept);
        }
    }

    #[test]
    fn redacting_twice_changes_nothing_more() {
        let text =
            format!("{GH} https://a:b@h/p?q#f TOKEN=x Bearer y password: \"w\"\nAuthorization: z");
        let once = r(&text);
        assert_eq!(r(&once), once);
        assert!(!once.contains(GH));
        for gone in ["a:b", "?q", "=x", " y", " z", "\"w\""] {
            assert!(!once.contains(gone), "{gone} in {once}");
        }
    }

    #[test]
    fn multibyte_text_around_secrets_is_kept() {
        assert_eq!(r(&format!("clé « {GH} » ✓")), "clé « [redacted] » ✓");
    }
}
