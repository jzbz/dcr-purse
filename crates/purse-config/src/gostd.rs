// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Go standard-library path, string, number, and host:port helpers ported for
//! exact parity with `dcrwallet`'s configuration pipeline (spec 21 §5.2).

#![allow(clippy::arithmetic_side_effects)]

use std::collections::HashSet;

/// Quotes a string like Go's `strconv.Quote` (`%q`).
#[must_use]
pub fn go_quote(s: &str) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0b' => out.push_str("\\v"),
            c if c < ' ' || c == '\x7f' => {
                let _ = write!(out, "\\x{:02x}", u32::from(c));
            }
            c if (0x80..=0x9f).contains(&u32::from(c)) || c == '\u{00a0}' || c == '\u{00ad}' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c if !c.is_control() => out.push(c),
            c if (c as u32) <= 0xffff => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => {
                let _ = write!(out, "\\U{:08x}", u32::from(c));
            }
        }
    }
    out.push('"');
    out
}

/// Unquotes a Go double-quoted string literal (`strconv.Unquote` for `"..."`).
///
/// Returns `Err("invalid syntax")` on any malformed literal, matching Go's
/// `strconv.ErrSyntax`.
pub fn go_unquote(s: &str) -> Result<String, &'static str> {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return Err("invalid syntax");
    }
    let inner = &s[1..s.len() - 1];
    if inner.contains('\n') {
        return Err("invalid syntax");
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            // Unescaped quote inside string.
            return Err("invalid syntax");
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        let esc = chars.next().ok_or("invalid syntax")?;
        match esc {
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\x0b'),
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            'x' => {
                let v = read_hex(&mut chars, 2)?;
                // Go embeds raw byte in string; for ASCII it is valid UTF-8,
                // for >=0x80 push as char? Wait: Go writes raw byte; only valid
                // UTF-8 is representable in Rust String. Reject invalid UTF-8
                // bytes only if >0x7f? Actually push byte via UTF-8 check:
                if v > 0x7f {
                    return Err("invalid syntax");
                }
                out.push(v as u8 as char);
            }
            'u' => {
                let v = read_hex(&mut chars, 4)?;
                let ch = char::from_u32(v).ok_or("invalid syntax")?;
                out.push(ch);
            }
            'U' => {
                let v = read_hex(&mut chars, 8)?;
                let ch = char::from_u32(v).ok_or("invalid syntax")?;
                out.push(ch);
            }
            '0'..='7' => {
                let d0 = (esc as u32) - ('0' as u32);
                let d1 = read_oct(&mut chars)?;
                let d2 = read_oct(&mut chars)?;
                let v = (d0 << 6) | (d1 << 3) | d2;
                if v > 0x7f {
                    return Err("invalid syntax");
                }
                out.push(v as u8 as char);
            }
            _ => return Err("invalid syntax"),
        }
    }
    Ok(out)
}

fn read_hex(chars: &mut std::str::Chars<'_>, n: usize) -> Result<u32, &'static str> {
    let mut val: u32 = 0;
    for _ in 0..n {
        let c = chars.next().ok_or("invalid syntax")?;
        let d = c.to_digit(16).ok_or("invalid syntax")?;
        val = (val << 4) | d;
    }
    Ok(val)
}

fn read_oct(chars: &mut std::str::Chars<'_>) -> Result<u32, &'static str> {
    let c = chars.next().ok_or("invalid syntax")?;
    if ('0'..='7').contains(&c) {
        Ok((c as u32) - ('0' as u32))
    } else {
        Err("invalid syntax")
    }
}

/// Parses a boolean like Go's `strconv.ParseBool`.
pub fn go_parse_bool(s: &str) -> Result<bool, String> {
    match s {
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Ok(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Ok(false),
        _ => Err(format!(
            "strconv.ParseBool: parsing {}: invalid syntax",
            go_quote(s)
        )),
    }
}

/// Parses a base-10 signed integer like Go's `strconv.ParseInt(s, 10, bitSize)`.
pub fn go_parse_int_base10(s: &str, bit_size: u32) -> Result<i64, String> {
    let syntax_err = || format!("strconv.ParseInt: parsing {}: invalid syntax", go_quote(s));
    let range_err = || {
        format!(
            "strconv.ParseInt: parsing {}: value out of range",
            go_quote(s)
        )
    };

    if s.is_empty() {
        return Err(syntax_err());
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return Err(syntax_err());
    }

    let cutoff: u64 = 1u64 << (bit_size - 1);
    let max_pos = cutoff - 1;
    let max_neg = cutoff;

    let mut acc: u64 = 0;
    let mut overflow = false;
    for b in rest.bytes() {
        let d = u64::from(b - b'0');
        match acc.checked_mul(10).and_then(|v| v.checked_add(d)) {
            Some(v) => acc = v,
            None => overflow = true,
        }
    }
    if overflow {
        return Err(range_err());
    }

    if neg {
        if acc > max_neg {
            return Err(range_err());
        }
        if acc == (1u64 << 63) {
            Ok(i64::MIN)
        } else {
            Ok(-(acc as i64))
        }
    } else {
        if acc > max_pos {
            return Err(range_err());
        }
        Ok(acc as i64)
    }
}

/// Parses a base-10 unsigned integer like Go's `strconv.ParseUint(s, 10, bitSize)`.
///
/// Note: Go's `ParseUint` rejects leading `+` and `-` as `invalid syntax`.
pub fn go_parse_uint_base10(s: &str, bit_size: u32) -> Result<u64, String> {
    let syntax_err = || format!("strconv.ParseUint: parsing {}: invalid syntax", go_quote(s));
    let range_err = || {
        format!(
            "strconv.ParseUint: parsing {}: value out of range",
            go_quote(s)
        )
    };

    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(syntax_err());
    }

    let max_val: u64 = if bit_size == 64 {
        u64::MAX
    } else {
        (1u64 << bit_size) - 1
    };

    let mut acc: u64 = 0;
    for b in s.bytes() {
        let d = u64::from(b - b'0');
        acc = acc
            .checked_mul(10)
            .and_then(|v| v.checked_add(d))
            .ok_or_else(range_err)?;
        if acc > max_val {
            return Err(range_err());
        }
    }
    Ok(acc)
}

/// Parses a 64-bit float like Go's `strconv.ParseFloat(s, 64)`.
pub fn go_parse_float64(s: &str) -> Result<f64, String> {
    let syntax_err = || {
        format!(
            "strconv.ParseFloat: parsing {}: invalid syntax",
            go_quote(s)
        )
    };
    let range_err = || {
        format!(
            "strconv.ParseFloat: parsing {}: value out of range",
            go_quote(s)
        )
    };

    if s.is_empty() || s.bytes().any(|b| b.is_ascii_whitespace() || b == b'_') {
        return Err(syntax_err());
    }

    let lower = s.to_ascii_lowercase();
    match lower.as_str() {
        "nan" => return Ok(f64::NAN),
        "inf" | "+inf" | "infinity" | "+infinity" => return Ok(f64::INFINITY),
        "-inf" | "-infinity" => return Ok(f64::NEG_INFINITY),
        _ => {}
    }

    // Reject Rust-accepted "+nan" / "-nan" which Go rejects!
    if lower == "+nan" || lower == "-nan" {
        return Err(syntax_err());
    }

    // Standard decimal float (rejecting trailing junk; Rust f64::parse handles
    // optional +/-, decimal digits, optional '.', optional e/E exponent).
    // Check syntax strictly first because Rust returns Ok(INFINITY) on huge exponents.
    if !is_valid_go_decimal_float(s) {
        return Err(syntax_err());
    }

    match s.parse::<f64>() {
        Ok(v) if v.is_infinite() => Err(range_err()),
        Ok(v) => Ok(v),
        Err(_) => Err(syntax_err()),
    }
}

fn is_valid_go_decimal_float(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut saw_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        saw_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            saw_digit = true;
            i += 1;
        }
    }
    if !saw_digit {
        return false;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut saw_exp = false;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            saw_exp = true;
            i += 1;
        }
        if !saw_exp {
            return false;
        }
    }
    i == bytes.len()
}

/// Splits a `host:port` string like Go's `net.SplitHostPort`, reproducing Go's
/// exact error strings.
pub fn split_host_port(hostport: &str) -> Result<(&str, &str), String> {
    let addr_err = |msg: &str| format!("address {hostport}: {msg}");

    let Some(colon) = hostport.rfind(':') else {
        return Err(addr_err("missing port in address"));
    };

    let (host, j, k) = if hostport.starts_with('[') {
        let Some(end) = hostport.find(']') else {
            return Err(addr_err("missing ']' in address"));
        };
        let after = end + 1;
        if after == hostport.len() {
            return Err(addr_err("missing port in address"));
        }
        if after != colon {
            if hostport.as_bytes()[after] == b':' {
                return Err(addr_err("too many colons in address"));
            }
            return Err(addr_err("missing port in address"));
        }
        (&hostport[1..end], 1, end + 1)
    } else {
        let host = &hostport[..colon];
        if host.contains(':') {
            return Err(addr_err("too many colons in address"));
        }
        (host, 0, 0)
    };

    if hostport[j..].contains('[') {
        return Err(addr_err("unexpected '[' in address"));
    }
    if hostport[k..].contains(']') {
        return Err(addr_err("unexpected ']' in address"));
    }

    let port = &hostport[colon + 1..];
    Ok((host, port))
}

/// Joins host and port like Go's `net.JoinHostPort`.
#[must_use]
pub fn join_host_port(host: &str, port: &str) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Normalizes an address by adding `default_port` if missing (`cfgutil.NormalizeAddress`).
pub fn normalize_address(addr: &str, default_port: &str) -> Result<String, String> {
    match split_host_port(addr) {
        Ok((host, port)) => Ok(join_host_port(host, port)),
        Err(orig_err) => {
            let candidate = join_host_port(addr, default_port);
            if split_host_port(&candidate).is_ok() {
                Ok(candidate)
            } else {
                Err(orig_err)
            }
        }
    }
}

/// Normalizes and deduplicates a list of addresses (`cfgutil.NormalizeAddresses`).
pub fn normalize_addresses(addrs: &[String], default_port: &str) -> Result<Vec<String>, String> {
    let mut normalized = Vec::with_capacity(addrs.len());
    let mut seen = HashSet::with_capacity(addrs.len());
    for addr in addrs {
        let norm = normalize_address(addr, default_port)?;
        if seen.insert(norm.clone()) {
            normalized.push(norm);
        }
    }
    Ok(normalized)
}

/// Expands `$VAR` and `${VAR}` like Go's `os.ExpandEnv` (`os/env.go`).
#[must_use]
pub fn expand_env(s: &str, getenv: &dyn Fn(&str) -> Option<String>) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            let (name, consumed) = get_shell_name(&s[i + 1..]);
            if name.is_empty() && consumed > 0 {
                // Bad syntax such as `${}` -> swallow like Go.
            } else if name.is_empty() {
                // Lone `$` before punctuation/space -> preserve `$`.
                out.push('$');
            } else if let Some(val) = getenv(name) {
                out.push_str(&val);
            }
            i += 1 + consumed;
        } else {
            let ch = s[i..].chars().next().expect("valid utf8");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn get_shell_name(s: &str) -> (&str, usize) {
    let bytes = s.as_bytes();
    if bytes[0] == b'{' {
        if bytes.len() > 2 && is_shell_special_var(bytes[1]) && bytes[2] == b'}' {
            return (&s[1..2], 3);
        }
        for i in 1..bytes.len() {
            if bytes[i] == b'}' {
                if i == 1 {
                    return ("", 2);
                }
                return (&s[1..i], i + 1);
            }
        }
        return ("", 1);
    }
    if is_shell_special_var(bytes[0]) {
        return (&s[0..1], 1);
    }
    let mut i = 0;
    while i < bytes.len() && is_alpha_num(bytes[i]) {
        i += 1;
    }
    (&s[..i], i)
}

fn is_shell_special_var(b: u8) -> bool {
    matches!(
        b,
        b'*' | b'#' | b'$' | b'@' | b'!' | b'?' | b'-' | b'0'..=b'9'
    )
}

fn is_alpha_num(b: u8) -> bool {
    b == b'_' || b.is_ascii_alphanumeric()
}

/// Go's `path.Base` (always forward-slash separated, used by go-flags for
/// `Usage: <name> [OPTIONS]`).
#[must_use]
pub fn path_base(mut path: &str) -> &str {
    if path.is_empty() {
        return ".";
    }
    while path.ends_with('/') {
        path = &path[..path.len() - 1];
    }
    if path.is_empty() {
        return "/";
    }
    match path.rfind('/') {
        Some(idx) => &path[idx + 1..],
        None => path,
    }
}

/// Go's `filepath.Base`, respecting Windows backslashes when `is_windows` is true.
#[must_use]
pub fn filepath_base(path: &str, is_windows: bool) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let is_sep = |b: u8| b == b'/' || (is_windows && b == b'\\');
    let sep_str = if is_windows { "\\" } else { "/" };

    let mut end = path.len();
    while end > 0 && is_sep(path.as_bytes()[end - 1]) {
        end -= 1;
    }
    let trimmed = &path[..end];
    let vol_len = if is_windows {
        windows_volume_name_len(trimmed)
    } else {
        0
    };
    let rest = &trimmed[vol_len..];
    if rest.is_empty() {
        return sep_str.to_string();
    }
    match rest.bytes().rposition(is_sep) {
        Some(idx) => rest[idx + 1..].to_string(),
        None => rest.to_string(),
    }
}

/// Go's `filepath.Ext`.
#[must_use]
pub fn filepath_ext(path: &str, is_windows: bool) -> &str {
    let bytes = path.as_bytes();
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        let b = bytes[i];
        if b == b'/' || (is_windows && b == b'\\') {
            break;
        }
        if b == b'.' {
            return &path[i..];
        }
    }
    ""
}

/// Go's `filepath.Clean` for POSIX or Windows (`is_windows`).
#[must_use]
pub fn filepath_clean(path: &str, is_windows: bool) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let sep = if is_windows { '\\' } else { '/' };
    let is_sep = |b: u8| b == b'/' || (is_windows && b == b'\\');

    let vol_len = if is_windows {
        windows_volume_name_len(path)
    } else {
        0
    };
    let vol: String = if is_windows {
        path[..vol_len].replace('/', "\\")
    } else {
        String::new()
    };
    let rest = &path[vol_len..];
    let bytes = rest.as_bytes();
    let rooted = !bytes.is_empty() && is_sep(bytes[0]);

    let mut parts: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && is_sep(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !is_sep(bytes[i]) {
            i += 1;
        }
        if start == i {
            break;
        }
        let comp = &rest[start..i];
        if comp == "." {
            continue;
        }
        if comp == ".." {
            if let Some(&last) = parts.last() {
                if last != ".." {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            } else if !rooted {
                parts.push("..");
            }
        } else {
            parts.push(comp);
        }
    }

    let mut out = vol;
    if rooted {
        out.push(sep);
    }
    for (idx, p) in parts.iter().enumerate() {
        if idx > 0 {
            out.push(sep);
        }
        out.push_str(p);
    }
    if out.is_empty() {
        return ".".to_string();
    }
    if is_windows && out.len() == vol_len && vol_len == 2 && out.as_bytes()[1] == b':' {
        out.push('.');
    }
    out
}

/// Go's `filepath.Join` for POSIX or Windows (`is_windows`).
#[must_use]
pub fn filepath_join(elems: &[&str], is_windows: bool) -> String {
    let non_empty: Vec<&str> = elems.iter().copied().filter(|e| !e.is_empty()).collect();
    if non_empty.is_empty() {
        return String::new();
    }
    let sep = if is_windows { "\\" } else { "/" };
    let joined = non_empty.join(sep);
    filepath_clean(&joined, is_windows)
}

fn windows_volume_name_len(path: &str) -> usize {
    let b = path.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return 2;
    }
    if b.len() >= 5 && (b[0] == b'\\' || b[0] == b'/') && (b[1] == b'\\' || b[1] == b'/') {
        // UNC \\host\share
        let mut i = 2;
        while i < b.len() && b[i] != b'\\' && b[i] != b'/' {
            i += 1;
        }
        if i > 2 && i < b.len() {
            i += 1;
            let share_start = i;
            while i < b.len() && b[i] != b'\\' && b[i] != b'/' {
                i += 1;
            }
            if i > share_start {
                return i;
            }
        }
    }
    0
}

/// Computes the OS-specific application data directory (`dcrutil.AppDataDir`).
#[must_use]
pub fn app_data_dir(
    goos: &str,
    app_name: &str,
    roaming: bool,
    getenv: &dyn Fn(&str) -> Option<String>,
) -> String {
    if app_name.is_empty() || app_name == "." {
        return ".".to_string();
    }
    let app_name = app_name.strip_prefix('.').unwrap_or(app_name);
    let mut chars = app_name.chars();
    let Some(first) = chars.next() else {
        return ".".to_string();
    };
    let rest: String = chars.collect();
    let app_name_upper = format!("{}{rest}", first.to_uppercase());
    let app_name_lower = format!("{}{rest}", first.to_lowercase());

    let is_windows = goos == "windows";
    let home_dir = || match goos {
        "plan9" => getenv("home").unwrap_or_default(),
        "windows" => getenv("USERPROFILE").unwrap_or_default(),
        _ => getenv("HOME").unwrap_or_default(),
    };

    match goos {
        "windows" => {
            let mut app_data = getenv("LOCALAPPDATA").unwrap_or_default();
            if roaming || app_data.is_empty() {
                app_data = getenv("APPDATA").unwrap_or_default();
            }
            if !app_data.is_empty() {
                return filepath_join(&[&app_data, &app_name_upper], is_windows);
            }
        }
        "darwin" => {
            let home = home_dir();
            if !home.is_empty() {
                return filepath_join(
                    &[&home, "Library", "Application Support", &app_name_upper],
                    false,
                );
            }
        }
        "plan9" => {
            let home = home_dir();
            if !home.is_empty() {
                return filepath_join(&[&home, &app_name_lower], false);
            }
        }
        _ => {
            let home = home_dir();
            if !home.is_empty() {
                return filepath_join(&[&home, &format!(".{app_name_lower}")], false);
            }
        }
    }

    ".".to_string()
}

/// Expands environment variables and leading `~` / `~user`, then cleans the
/// path (`config.go:201-251`, spec 21 §5.2.1).
#[must_use]
pub fn clean_and_expand_path(
    path: &str,
    is_windows: bool,
    getenv: &dyn Fn(&str) -> Option<String>,
    current_home: &dyn Fn() -> Option<String>,
    lookup_home: &dyn Fn(&str) -> Option<String>,
) -> String {
    if path.is_empty() {
        return String::new();
    }
    let expanded = expand_env(path, getenv);
    if !expanded.starts_with('~') {
        return filepath_clean(&expanded, is_windows);
    }

    let after_tilde = &expanded[1..];
    let sep_idx = if is_windows {
        after_tilde.find(['\\', '/'])
    } else {
        after_tilde.find('/')
    };
    let (user_name, rest) = match sep_idx {
        Some(idx) => (&after_tilde[..idx], &after_tilde[idx..]),
        None => ("", after_tilde),
    };

    let home = if user_name.is_empty() {
        current_home().unwrap_or_default()
    } else {
        lookup_home(user_name).unwrap_or_default()
    };
    let home = if home.is_empty() { "." } else { &home };
    filepath_join(&[home, rest], is_windows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_normalize_match_go() {
        assert_eq!(normalize_address("", "9110").unwrap(), ":9110");
        assert_eq!(
            normalize_address("localhost", "9110").unwrap(),
            "localhost:9110"
        );
        assert_eq!(normalize_address("::1", "9110").unwrap(), "[::1]:9110");
        assert_eq!(
            normalize_address("[::1]", "9110").unwrap_err(),
            "address [::1]: missing port in address"
        );
        assert_eq!(
            normalize_address("127.0.0.1:0", "9110").unwrap(),
            "127.0.0.1:0"
        );
    }

    #[test]
    fn parse_int_uint_float_bool_match_go() {
        assert_eq!(go_parse_int_base10("-42", 64).unwrap(), -42);
        assert_eq!(
            go_parse_int_base10("0x10", 64).unwrap_err(),
            "strconv.ParseInt: parsing \"0x10\": invalid syntax"
        );
        assert_eq!(
            go_parse_uint_base10("+5", 32).unwrap_err(),
            "strconv.ParseUint: parsing \"+5\": invalid syntax"
        );
        assert_eq!(
            go_parse_uint_base10("-1", 32).unwrap_err(),
            "strconv.ParseUint: parsing \"-1\": invalid syntax"
        );
        assert!(go_parse_float64("NaN").unwrap().is_nan());
        assert!(
            go_parse_float64("1e400")
                .unwrap_err()
                .contains("value out of range")
        );
        assert!(go_parse_bool("TRUE").unwrap());
        assert!(!go_parse_bool("f").unwrap());
    }

    #[test]
    fn app_data_dir_matches_dcrutil() {
        let env = |k: &str| match k {
            "HOME" => Some("/home/alice".to_string()),
            "LOCALAPPDATA" => Some("C:\\Users\\Alice\\AppData\\Local".to_string()),
            _ => None,
        };
        assert_eq!(
            app_data_dir("linux", "dcr-purse", false, &env),
            "/home/alice/.dcr-purse"
        );
        assert_eq!(
            app_data_dir("darwin", "dcr-purse", false, &env),
            "/home/alice/Library/Application Support/Dcr-purse"
        );
        assert_eq!(
            app_data_dir("windows", "dcr-purse", false, &env),
            "C:\\Users\\Alice\\AppData\\Local\\Dcr-purse"
        );
    }

    #[test]
    fn expand_and_clean_tilde_and_env() {
        let env = |k: &str| (k == "FOO").then(|| "bar".to_string());
        let cur = || Some("/home/alice".to_string());
        let lookup = |u: &str| (u == "bob").then(|| "/home/bob".to_string());
        assert_eq!(
            clean_and_expand_path("~/$FOO/../baz", false, &env, &cur, &lookup),
            "/home/alice/baz"
        );
        assert_eq!(
            clean_and_expand_path("~bob/dir", false, &env, &cur, &lookup),
            "/home/bob/dir"
        );
        assert_eq!(
            clean_and_expand_path("~nope/dir", false, &env, &cur, &lookup),
            "dir"
        );
    }

    #[test]
    fn go_quote_latin1_matches_go_strconv() {
        assert_eq!(
            go_quote("\x07\x7f\u{0080}\u{009f}\u{00a0}\u{00ad}\u{00e9}\u{00ff}"),
            "\"\\a\\x7f\\u0080\\u009f\\u00a0\\u00ad\u{00e9}\u{00ff}\""
        );
    }
}
