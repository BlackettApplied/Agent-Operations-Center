//! Observer configuration stored in `~/.aoc/config.toml` (`%USERPROFILE%\.aoc\config.toml`).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObserverConfig {
    pub server_url: Option<String>,
    /// Optional explicit signing audience override; defaults to normalized `server_url`.
    pub audience: Option<String>,
    /// Optional local RustDesk ID reported during enrollment inventory.
    pub rustdesk_id: Option<String>,
}

pub fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("config.toml")
}

pub fn load_config(data_dir: &Path) -> Result<ObserverConfig, String> {
    let path = config_path(data_dir);
    if !path.exists() {
        return Ok(ObserverConfig::default());
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_config(&raw).map_err(|e| format!("failed to parse {}: {e}", path.display()))
}

pub fn save_config(data_dir: &Path, cfg: &ObserverConfig) -> Result<(), String> {
    fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create {}: {e}", data_dir.display()))?;
    let path = config_path(data_dir);
    let content = format_config(cfg);
    fs::write(&path, content)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

/// Parse flat `key = "value"` (or `'value'`) config.toml lines.
pub fn parse_config(raw: &str) -> Result<ObserverConfig, String> {
    let mut cfg = ObserverConfig::default();
    let mut seen = std::collections::HashSet::new();

    for (idx, line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let line = if idx == 0 {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            return Err(format!("line {line_no}: expected `key = \"value\"`"));
        };
        let key = raw_key.trim();
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!("line {line_no}: invalid key '{key}'"));
        }

        let val = raw_val.trim_start();
        if val.is_empty() || val.starts_with('#') {
            return Err(format!("line {line_no}: missing value for '{key}'"));
        }

        // Like TOML, a key given twice is an error, not a silent last-one-wins.
        if !seen.insert(key.to_string()) {
            return Err(format!("line {line_no}: duplicate key '{key}'"));
        }
        // Triple-quoted strings are not read: the old writer only used them for values with
        // newlines or both quote kinds, which a URL or RustDesk id never has.
        match key {
            "server_url" => cfg.server_url = Some(parse_toml_string(val, key, line_no)?),
            "audience" => cfg.audience = Some(parse_toml_string(val, key, line_no)?),
            "rustdesk_id" => cfg.rustdesk_id = Some(parse_toml_string(val, key, line_no)?),
            _ => {
                // Ignore unknown keys, still validating quoted string syntax if present.
                if val.starts_with('"') || val.starts_with('\'') {
                    let _ = parse_toml_string(val, key, line_no)?;
                }
            }
        }
    }

    Ok(cfg)
}

/// Format `ObserverConfig` in the flat `key = "value"` format `toml::to_string_pretty` wrote.
pub fn format_config(cfg: &ObserverConfig) -> String {
    let mut out = String::new();
    for (key, value) in [
        ("server_url", cfg.server_url.as_deref()),
        ("audience", cfg.audience.as_deref()),
        ("rustdesk_id", cfg.rustdesk_id.as_deref()),
    ] {
        if let Some(v) = value {
            out.push_str(key);
            out.push_str(" = \"");
            push_escaped_basic_string(&mut out, v);
            out.push_str("\"\n");
        }
    }
    out
}

fn parse_toml_string(val: &str, key: &str, line_no: usize) -> Result<String, String> {
    if let Some(rest) = val.strip_prefix('"') {
        parse_basic_string(rest, line_no)
    } else if let Some(rest) = val.strip_prefix('\'') {
        parse_literal_string(rest, line_no)
    } else {
        Err(format!("line {line_no}: expected quoted string for '{key}'"))
    }
}

fn parse_basic_string(rest: &str, line_no: usize) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = rest.char_indices();

    while let Some((idx, c)) = chars.next() {
        match c {
            '"' => {
                check_trailing(&rest[idx + 1..], line_no)?;
                return Ok(out);
            }
            '\\' => {
                let Some((_, esc)) = chars.next() else {
                    return Err(format!("line {line_no}: unterminated escape sequence"));
                };
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\x08'),
                    'f' => out.push('\x0c'),
                    'u' => out.push(parse_unicode_escape(&mut chars, 4, line_no)?),
                    'U' => out.push(parse_unicode_escape(&mut chars, 8, line_no)?),
                    other => {
                        return Err(format!("line {line_no}: unknown escape '\\{other}'"));
                    }
                }
            }
            c if ((c as u32) < 0x20 && c != '\t') || c == '\x7f' => {
                return Err(format!(
                    "line {line_no}: unescaped control character in string"
                ));
            }
            c => out.push(c),
        }
    }

    Err(format!("line {line_no}: unterminated string"))
}

fn parse_literal_string(rest: &str, line_no: usize) -> Result<String, String> {
    let mut out = String::new();
    for (idx, c) in rest.char_indices() {
        if c == '\'' {
            check_trailing(&rest[idx + 1..], line_no)?;
            return Ok(out);
        }
        if ((c as u32) < 0x20 && c != '\t') || c == '\x7f' {
            return Err(format!(
                "line {line_no}: unescaped control character in literal string"
            ));
        }
        out.push(c);
    }
    Err(format!("line {line_no}: unterminated literal string"))
}

fn parse_unicode_escape(
    chars: &mut std::str::CharIndices<'_>,
    digits: usize,
    line_no: usize,
) -> Result<char, String> {
    let mut hex = String::with_capacity(digits);
    for _ in 0..digits {
        let Some((_, c)) = chars.next() else {
            return Err(format!("line {line_no}: truncated unicode escape"));
        };
        if !c.is_ascii_hexdigit() {
            return Err(format!("line {line_no}: invalid hex digit '{c}' in unicode escape"));
        }
        hex.push(c);
    }
    let code = u32::from_str_radix(&hex, 16)
        .map_err(|_| format!("line {line_no}: invalid unicode escape '\\u{hex}'"))?;
    char::from_u32(code)
        .ok_or_else(|| format!("line {line_no}: invalid unicode scalar value 0x{hex}"))
}

fn check_trailing(trailing: &str, line_no: usize) -> Result<(), String> {
    let t = trailing.trim();
    if t.is_empty() || t.starts_with('#') {
        Ok(())
    } else {
        Err(format!(
            "line {line_no}: unexpected trailing characters '{t}'"
        ))
    }
}

fn push_escaped_basic_string(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\x7f' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

/// Validate and normalize a server URL (strips whitespace and trailing slashes).
pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(format!(
            "invalid server URL '{raw}': must start with http:// or https://"
        ));
    }
    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err(format!("invalid server URL '{raw}': missing host"));
    }
    Ok(trimmed.to_string())
}

/// Split a normalized server URL into `(origin, base_path)` with no trailing slash.
/// Example: `"http://127.0.0.1:3001"` -> `("http://127.0.0.1:3001", "")`.
pub fn split_server_url(server: &str) -> (String, String) {
    let trimmed = server.trim().trim_end_matches('/');
    if let Some(scheme_end) = trimmed.find("://") {
        let rest_start = scheme_end + 3;
        if let Some(slash_rel) = trimmed[rest_start..].find('/') {
            let split = rest_start + slash_rel;
            return (trimmed[..split].to_string(), trimmed[split..].to_string());
        }
    }
    (trimmed.to_string(), String::new())
}

/// Resolve the signing audience (never derived from forwarded headers).
pub fn effective_audience(cfg: &ObserverConfig, normalized_server_url: &str) -> String {
    if let Some(ref aud) = cfg.audience {
        let trimmed = aud.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    normalized_server_url.trim_end_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_all_and_empty() {
        let empty = ObserverConfig::default();
        assert_eq!(format_config(&empty), "");
        assert_eq!(parse_config(&format_config(&empty)).unwrap(), empty);

        let full = ObserverConfig {
            server_url: Some("http://100.1.2.3:3001".to_string()),
            audience: Some("https://aoc.example.ts.net".to_string()),
            rustdesk_id: Some("123 456 789".to_string()),
        };
        let rendered = format_config(&full);
        assert_eq!(
            rendered,
            "server_url = \"http://100.1.2.3:3001\"\naudience = \"https://aoc.example.ts.net\"\nrustdesk_id = \"123 456 789\"\n"
        );
        assert_eq!(parse_config(&rendered).unwrap(), full);
    }

    #[test]
    fn reads_old_toml_format_and_literal_strings() {
        // Matches output produced by toml::to_string_pretty, plus CRLF and literal strings.
        let old = "\u{feff}server_url = \"http://100.1.2.3:3001\"\r\naudience = 'http://100.1.2.3:3001/path\\raw\"ok'\r\nrustdesk_id = '987654321'\r\n";
        let parsed = parse_config(old).unwrap();
        assert_eq!(parsed.server_url.as_deref(), Some("http://100.1.2.3:3001"));
        assert_eq!(
            parsed.audience.as_deref(),
            Some(r#"http://100.1.2.3:3001/path\raw"ok"#)
        );
        assert_eq!(parsed.rustdesk_id.as_deref(), Some("987654321"));
    }

    #[test]
    fn escapes_round_trip_and_unicode() {
        let tricky = ObserverConfig {
            server_url: Some("a\"b\\c\nd\te\rf\x1bg".to_string()),
            audience: None,
            rustdesk_id: None,
        };
        let rendered = format_config(&tricky);
        assert_eq!(
            rendered,
            "server_url = \"a\\\"b\\\\c\\nd\\te\\rf\\u001bg\"\n"
        );
        assert_eq!(parse_config(&rendered).unwrap(), tricky);

        // Explicit \uXXXX and \UXXXXXXXX escapes on read.
        let parsed = parse_config("server_url = \"\\u0041\\u00e9\\U0001F600\"\n").unwrap();
        assert_eq!(parsed.server_url.as_deref(), Some("Aé😀"));
    }

    #[test]
    fn ignores_comments_blank_lines_and_preserves_hash_in_strings() {
        let raw = r#"
# Top-level comment
   # Indented comment

server_url = "http://100.1.2.3:3001#frag" # inline comment
audience = 'http://host/#keep'   # another comment

rustdesk_id = "12345"
"#;
        let parsed = parse_config(raw).unwrap();
        assert_eq!(
            parsed.server_url.as_deref(),
            Some("http://100.1.2.3:3001#frag")
        );
        assert_eq!(parsed.audience.as_deref(), Some("http://host/#keep"));
        assert_eq!(parsed.rustdesk_id.as_deref(), Some("12345"));
    }

    #[test]
    fn ignores_unknown_keys() {
        let raw = r#"
future_flag = true
extra_num = 42
extra_str = "ignored # value"
extra_lit = 'ignored'
server_url = "http://100.1.2.3:3001"
"#;
        let parsed = parse_config(raw).unwrap();
        assert_eq!(
            parsed,
            ObserverConfig {
                server_url: Some("http://100.1.2.3:3001".to_string()),
                audience: None,
                rustdesk_id: None,
            }
        );
    }

    #[test]
    fn malformed_lines_report_line_number() {
        let cases = [
            ("server_url = \"ok\"\nbad line without equals\n", "line 2"),
            ("\n\n= \"missing key\"\n", "line 3"),
            ("server_url = \n", "line 1"),
            ("server_url = # only comment\n", "line 1"),
            ("server_url = 12345\n", "line 1"),
            ("server_url = \"a\"\nserver_url = \"b\"\n", "line 2"),
            ("server_url = \"unterminated\n", "line 1"),
            ("server_url = 'unterminated\n", "line 1"),
            ("server_url = \"bad \\q escape\"\n", "line 1"),
            ("server_url = \"bad \\u12G4\"\n", "line 1"),
            ("server_url = \"ok\" trailing\n", "line 1"),
            ("server_url = 'ok' trailing\n", "line 1"),
            ("bad key = \"v\"\n", "line 1"),
        ];
        for (input, expected_line) in cases {
            let err = parse_config(input).expect_err(&format!("expected error for: {input:?}"));
            assert!(
                err.contains(expected_line),
                "expected '{expected_line}' in error '{err}' for input {input:?}"
            );
        }
    }
}
