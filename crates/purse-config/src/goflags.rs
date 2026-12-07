// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Generalized `github.com/jessevdk/go-flags` v1.5.0 command-line parser, INI
//! configuration reader, and help renderer (spec 21 §4.1, OQ1 (a), OQ3 (a)).

#![allow(clippy::arithmetic_side_effects)]

use std::collections::HashSet;

use crate::gostd::{
    go_parse_bool, go_parse_float64, go_parse_int_base10, go_parse_uint_base10, go_unquote,
    path_base,
};

/// Option value kind matching the Go field types of `dcrwallet/config.go`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptKind {
    /// `bool`
    Bool,
    /// `string`
    String,
    /// `[]string`
    StringSlice,
    /// `uint32`
    Uint32,
    /// Go platform `int` (64-bit on 64-bit platforms)
    Int,
    /// `int64`
    Int64,
    /// Go platform `uint` (64-bit on 64-bit platforms)
    Uint,
    /// `*uint`
    OptUint,
    /// `*cfgutil.ExplicitString`
    ExplicitString,
    /// `*cfgutil.AmountFlag`
    AmountFlag,
    /// `*cfgutil.CurveFlag`
    CurveFlag,
}

impl OptKind {
    /// Reflected Go type name printed inside go-flags conversion errors
    /// (`invalid argument for flag ... (expected <GoType>): ...`).
    #[must_use]
    pub const fn go_type_name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::String => "string",
            Self::StringSlice => "[]string",
            Self::Uint32 => "uint32",
            Self::Int => "int",
            Self::Int64 => "int64",
            Self::Uint => "uint",
            Self::OptUint => "*uint",
            Self::ExplicitString => "*cfgutil.ExplicitString",
            Self::AmountFlag => "*cfgutil.AmountFlag",
            Self::CurveFlag => "*cfgutil.CurveFlag",
        }
    }

    /// Whether go-flags allows a separate next argument starting with `-<digit>`
    /// without treating it as an option (`option.go:459-472`).
    #[must_use]
    pub const fn allows_negative_arg(self) -> bool {
        matches!(self, Self::Int | Self::Int64)
    }

    /// Whether this option takes no value on the command line.
    #[must_use]
    pub const fn is_bool(self) -> bool {
        matches!(self, Self::Bool)
    }
}

/// Option group specification.
#[derive(Debug, Clone, Copy)]
pub struct GroupSpec {
    /// Display & INI section name (e.g. `"Application Options"`).
    pub name: &'static str,
    /// Optional namespace prefix (e.g. `"ticketbuyer"` or `"vsp"`).
    pub namespace: &'static str,
}

/// Option specification in struct / help order.
#[derive(Debug, Clone, Copy)]
pub struct OptSpec {
    /// Unique index (0..81).
    pub index: usize,
    /// Group index into the groups table (`0` = Application, `1` = Ticket Buyer, `2` = VSP).
    pub group: usize,
    /// Full namespaced long flag name (e.g. `"configfile"`, `"ticketbuyer.limit"`).
    pub long: &'static str,
    /// Optional single-character short flag name (e.g. `Some('C')`).
    pub short: Option<char>,
    /// Go struct field name accepted as an INI alternative key (case-sensitive).
    pub field: &'static str,
    /// Option value kind.
    pub kind: OptKind,
    /// Whether `default-mask:"-"` is set (suppresses `(default: ...)` in help).
    pub hide_default: bool,
    /// Exact go-flags description string.
    pub description: &'static str,
}

impl OptSpec {
    /// Formats the option name as go-flags prints it in CLI error messages
    /// (`Option.String()` in `go-flags@v1.5.0/option.go`).
    #[must_use]
    pub fn flag_display(&self, is_windows: bool) -> String {
        if is_windows {
            match self.short {
                Some(c) => format!("/{c}, /{}", self.long),
                None => format!("/{}", self.long),
            }
        } else {
            match self.short {
                Some(c) => format!("-{c}, --{}", self.long),
                None => format!("--{}", self.long),
            }
        }
    }
}

/// Parsed typed value produced for an option assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedValue {
    /// Boolean flag value.
    Bool(bool),
    /// Plain string or `*ExplicitString` value.
    String(String),
    /// `uint32` value.
    Uint32(u32),
    /// Signed integer (`int` / `int64`).
    Int64(i64),
    /// Unsigned integer (`uint` / `*uint`).
    Uint64(u64),
    /// Amount in atoms (`*AmountFlag`).
    Amount(i64),
    /// Curve identifier string (`"P-256"`, `"P-384"`, `"P-521"`, `"Ed25519"`).
    Curve(&'static str),
}

/// Outcome of parsing CLI arguments with go-flags v1.5.0 semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliParseError {
    /// `-h`, `--help` (or `/?` on Windows) was encountered.
    HelpRequested,
    /// Any other go-flags parse error (message matches go-flags verbatim).
    Message(String),
}

/// Sink that receives parsed values from CLI or INI parsing.
pub trait ValueSink {
    /// Applies a single parsed value for option `spec`.
    ///
    /// For `OptKind::StringSlice`, `clear_slice_first` is `true` on the first
    /// CLI occurrence of that slice option so CLI overrides INI values.
    fn apply(&mut self, spec: &OptSpec, value: ParsedValue, clear_slice_first: bool);
}

/// Converts a raw string value into a [`ParsedValue`] for `kind`, returning
/// Go's exact error tail on failure.
pub fn convert_value(kind: OptKind, raw: &str) -> Result<ParsedValue, String> {
    match kind {
        OptKind::Bool => go_parse_bool(raw).map(ParsedValue::Bool),
        OptKind::String | OptKind::StringSlice | OptKind::ExplicitString => {
            Ok(ParsedValue::String(raw.to_string()))
        }
        OptKind::Uint32 => {
            let v = go_parse_uint_base10(raw, 32)?;
            Ok(ParsedValue::Uint32(v as u32))
        }
        OptKind::Int | OptKind::Int64 => {
            let v = go_parse_int_base10(raw, 64)?;
            Ok(ParsedValue::Int64(v))
        }
        OptKind::Uint | OptKind::OptUint => {
            let v = go_parse_uint_base10(raw, 64)?;
            Ok(ParsedValue::Uint64(v))
        }
        OptKind::AmountFlag => {
            let trimmed = raw.strip_suffix(" DCR").unwrap_or(raw);
            let f = go_parse_float64(trimmed)?;
            let amt = purse_dcrutil::new_amount(f).map_err(|e| e.to_string())?;
            Ok(ParsedValue::Amount(amt.0))
        }
        OptKind::CurveFlag => match raw {
            "P-256" => Ok(ParsedValue::Curve("P-256")),
            "P-384" => Ok(ParsedValue::Curve("P-384")),
            "P-521" => Ok(ParsedValue::Curve("P-521")),
            "Ed25519" => Ok(ParsedValue::Curve("Ed25519")),
            other => Err(format!("unrecognized curve {other}")),
        },
    }
}

/// Parses command-line arguments (excluding `argv[0]`) with go-flags v1.5.0
/// semantics (`HelpFlag | PrintErrors | PassDoubleDash`).
///
/// Returns the collected positional arguments on success.
pub fn parse_cli(
    args: &[String],
    options: &[OptSpec],
    is_windows: bool,
    sink: &mut dyn ValueSink,
) -> Result<Vec<String>, CliParseError> {
    let mut positional = Vec::new();
    let mut seen_slices: HashSet<usize> = HashSet::new();
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        i += 1;

        if !is_windows {
            if arg == "--" {
                positional.extend_from_slice(&args[i..]);
                break;
            }
            if is_posix_long(arg) {
                let body = &arg[2..];
                let (name, inline) = match body.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (body, None),
                };
                if name == "help" {
                    return Err(CliParseError::HelpRequested);
                }
                let Some(spec) = options.iter().find(|o| o.long == name) else {
                    return Err(CliParseError::Message(format!("unknown flag `{name}'")));
                };
                apply_cli_opt(spec, inline, args, &mut i, false, &mut seen_slices, sink)?;
                continue;
            }
            if is_posix_short(arg) {
                let mut rest = &arg[1..];
                while !rest.is_empty() {
                    let ch = rest.chars().next().expect("non-empty");
                    let after = &rest[ch.len_utf8()..];
                    if ch == 'h' {
                        return Err(CliParseError::HelpRequested);
                    }
                    let Some(spec) = options.iter().find(|o| o.short == Some(ch)) else {
                        return Err(CliParseError::Message(format!("unknown flag `{ch}'")));
                    };
                    if spec.kind.is_bool() {
                        if let Some(after_eq) = after.strip_prefix('=') {
                            let _ = after_eq;
                            return Err(CliParseError::Message(format!(
                                "bool flag `{}' cannot have an argument",
                                spec.flag_display(false)
                            )));
                        }
                        sink.apply(spec, ParsedValue::Bool(true), false);
                        rest = after;
                    } else {
                        let inline = if let Some(v) = after.strip_prefix('=') {
                            Some(v)
                        } else if !after.is_empty() {
                            Some(after)
                        } else {
                            None
                        };
                        apply_cli_opt(spec, inline, args, &mut i, false, &mut seen_slices, sink)?;
                        break;
                    }
                }
                continue;
            }
            positional.push(arg.clone());
        } else {
            // Windows optstyle: `/name`, `/name:value`, `/x`, `/x:value`, `/?`, `/h`, `/help`
            // (go-flags v1.5.0 `optstyle_windows.go`).
            if arg == "--" {
                positional.extend_from_slice(&args[i..]);
                break;
            }
            if let Some(body) = arg.strip_prefix('/').filter(|b| !b.is_empty()) {
                let (name, inline) = match body.split_once(':') {
                    Some((n, v)) => (n, Some(v)),
                    None => (body, None),
                };
                if name == "?" || name == "h" || name == "help" {
                    return Err(CliParseError::HelpRequested);
                }
                let spec = if name.chars().count() == 1 {
                    let ch = name.chars().next().expect("1 char");
                    options
                        .iter()
                        .find(|o| o.short == Some(ch))
                        .or_else(|| options.iter().find(|o| o.long == name))
                } else {
                    options.iter().find(|o| o.long == name)
                };
                let Some(spec) = spec else {
                    return Err(CliParseError::Message(format!("unknown flag `{name}'")));
                };
                apply_cli_opt(spec, inline, args, &mut i, true, &mut seen_slices, sink)?;
                continue;
            }
            // Also support POSIX `--` / `-` on Windows when someone passes them
            // (matching go-flags' fallback or standard scripts? Actually go-flags
            // v1.5.0 `optstyle_windows.go` ONLY checks `arg[0] == '/'` AND `-`!
            // Let's check: `argumentIsOption` on Windows checks `arg[0] == '-' || arg[0] == '/'`!).
            if is_posix_long(arg) {
                let body = &arg[2..];
                let (name, inline) = match body.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (body, None),
                };
                if name == "help" {
                    return Err(CliParseError::HelpRequested);
                }
                let Some(spec) = options.iter().find(|o| o.long == name) else {
                    return Err(CliParseError::Message(format!("unknown flag `{name}'")));
                };
                apply_cli_opt(spec, inline, args, &mut i, true, &mut seen_slices, sink)?;
                continue;
            }
            if is_posix_short(arg) {
                let mut rest = &arg[1..];
                while !rest.is_empty() {
                    let ch = rest.chars().next().expect("non-empty");
                    let after = &rest[ch.len_utf8()..];
                    if ch == 'h' {
                        return Err(CliParseError::HelpRequested);
                    }
                    let Some(spec) = options.iter().find(|o| o.short == Some(ch)) else {
                        return Err(CliParseError::Message(format!("unknown flag `{ch}'")));
                    };
                    if spec.kind.is_bool() {
                        if after.starts_with('=') {
                            return Err(CliParseError::Message(format!(
                                "bool flag `{}' cannot have an argument",
                                spec.flag_display(true)
                            )));
                        }
                        sink.apply(spec, ParsedValue::Bool(true), false);
                        rest = after;
                    } else {
                        let inline = if let Some(v) = after.strip_prefix('=') {
                            Some(v)
                        } else if !after.is_empty() {
                            Some(after)
                        } else {
                            None
                        };
                        apply_cli_opt(spec, inline, args, &mut i, true, &mut seen_slices, sink)?;
                        break;
                    }
                }
                continue;
            }
            positional.push(arg.clone());
        }
    }

    Ok(positional)
}

fn is_posix_long(arg: &str) -> bool {
    let b = arg.as_bytes();
    b.len() >= 3 && b[0] == b'-' && b[1] == b'-' && b[2] != b'-'
}

fn is_posix_short(arg: &str) -> bool {
    let b = arg.as_bytes();
    b.len() >= 2 && b[0] == b'-' && b[1] != b'-'
}

fn looks_like_option(arg: &str, is_windows: bool) -> bool {
    if is_posix_long(arg) || is_posix_short(arg) || arg == "--" {
        return true;
    }
    if is_windows && arg.starts_with('/') && arg.len() > 1 {
        return true;
    }
    false
}

fn is_negative_number_token(arg: &str) -> bool {
    let b = arg.as_bytes();
    b.len() >= 2 && b[0] == b'-' && b[1].is_ascii_digit()
}

fn apply_cli_opt(
    spec: &OptSpec,
    inline: Option<&str>,
    args: &[String],
    idx: &mut usize,
    is_windows: bool,
    seen_slices: &mut HashSet<usize>,
    sink: &mut dyn ValueSink,
) -> Result<(), CliParseError> {
    if spec.kind.is_bool() {
        if inline.is_some() {
            return Err(CliParseError::Message(format!(
                "bool flag `{}' cannot have an argument",
                spec.flag_display(is_windows)
            )));
        }
        sink.apply(spec, ParsedValue::Bool(true), false);
        return Ok(());
    }

    let raw_arg = match inline {
        Some(v) => v,
        None => {
            if *idx >= args.len() {
                return Err(CliParseError::Message(format!(
                    "expected argument for flag `{}'",
                    spec.flag_display(is_windows)
                )));
            }
            let next = &args[*idx];
            if looks_like_option(next, is_windows)
                && !(spec.kind.allows_negative_arg() && is_negative_number_token(next))
            {
                return Err(CliParseError::Message(format!(
                    "expected argument for flag `{}', but got option `{next}'",
                    spec.flag_display(is_windows)
                )));
            }
            *idx += 1;
            next.as_str()
        }
    };

    // go-flags v1.5.0 unquotes any CLI value beginning with `"` (`convert.go:351-357`).
    let unquoted_owned;
    let val_str = if raw_arg.starts_with('"') {
        match go_unquote(raw_arg) {
            Ok(u) => {
                unquoted_owned = u;
                unquoted_owned.as_str()
            }
            Err(e) => {
                return Err(CliParseError::Message(format!(
                    "invalid argument for flag `{}' (expected {}): {e}",
                    spec.flag_display(is_windows),
                    spec.kind.go_type_name()
                )));
            }
        }
    } else {
        raw_arg
    };

    let parsed = convert_value(spec.kind, val_str).map_err(|tail| {
        CliParseError::Message(format!(
            "invalid argument for flag `{}' (expected {}): {tail}",
            spec.flag_display(is_windows),
            spec.kind.go_type_name()
        ))
    })?;

    let clear_slice_first = spec.kind == OptKind::StringSlice && seen_slices.insert(spec.index);
    sink.apply(spec, parsed, clear_slice_first);
    Ok(())
}

/// Parses an INI configuration file with go-flags v1.5.0 semantics
/// (`ini.go:374-615`, spec 21 §4.1.4).
///
/// Sections are applied deterministically in file order (ADR-0012 Rule 3).
pub fn parse_ini(
    file_name: &str,
    content: &str,
    groups: &[GroupSpec],
    options: &[OptSpec],
    sink: &mut dyn ValueSink,
) -> Result<(), String> {
    struct Entry<'a> {
        line: usize,
        key: &'a str,
        val: String,
    }
    struct Section<'a> {
        name: String,
        entries: Vec<Entry<'a>>,
    }

    let mut sections: Vec<Section<'_>> = vec![Section {
        name: String::new(),
        entries: Vec::new(),
    }];
    let mut cur_sec_idx = 0usize;

    for (zero_line, raw_line) in content.split('\n').enumerate() {
        let line_no = zero_line + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') {
                return Err(format!("{file_name}:{line_no}: malformed section header"));
            }
            let sec_name = line[1..line.len() - 1].trim();
            if sec_name.is_empty() {
                return Err(format!("{file_name}:{line_no}: empty section name"));
            }
            if let Some(existing) = sections
                .iter()
                .position(|s| s.name.eq_ignore_ascii_case(sec_name))
            {
                cur_sec_idx = existing;
            } else {
                sections.push(Section {
                    name: sec_name.to_string(),
                    entries: Vec::new(),
                });
                cur_sec_idx = sections.len() - 1;
            }
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            return Err(format!(
                "{file_name}:{line_no}: malformed key=value ({line})"
            ));
        };
        let key = raw_key.trim();
        let val_trimmed = raw_val.trim();
        let val = if val_trimmed.starts_with('"') {
            go_unquote(val_trimmed).map_err(|e| format!("{file_name}:{line_no}: {e}"))?
        } else {
            val_trimmed.to_string()
        };
        sections[cur_sec_idx].entries.push(Entry {
            line: line_no,
            key,
            val,
        });
    }

    for sec in &sections {
        if sec.name.is_empty() && sec.entries.is_empty() {
            continue;
        }
        let searched_groups: Vec<usize> = if sec.name.is_empty() {
            (0..groups.len()).collect()
        } else if let Some(g_idx) = groups
            .iter()
            .position(|g| g.name.eq_ignore_ascii_case(&sec.name))
        {
            if g_idx == 0 {
                // `[Application Options]` reaches its nested groups too.
                (0..groups.len()).collect()
            } else {
                vec![g_idx]
            }
        } else {
            return Err(format!("could not find option group `{}'", sec.name));
        };

        for entry in &sec.entries {
            let Some(spec) = find_ini_option(entry.key, &searched_groups, options) else {
                return Err(format!(
                    "{file_name}:{}: unknown option: {}",
                    entry.line, entry.key
                ));
            };
            let parsed = if spec.kind.is_bool() {
                if entry.val.is_empty() {
                    ParsedValue::Bool(true)
                } else {
                    go_parse_bool(&entry.val)
                        .map(ParsedValue::Bool)
                        .map_err(|e| format!("{file_name}:{}: {e}", entry.line))?
                }
            } else {
                convert_value(spec.kind, &entry.val)
                    .map_err(|e| format!("{file_name}:{}: {e}", entry.line))?
            };
            sink.apply(spec, parsed, false);
        }
    }

    Ok(())
}

fn find_ini_option<'a>(
    key: &str,
    searched_groups: &[usize],
    options: &'a [OptSpec],
) -> Option<&'a OptSpec> {
    if key.is_empty() {
        // go-flags v1.5.0 quirk: absent ini-name tag matches empty key on first
        // option of the first searched group (`ini.go:523-525`, spec 21 §4.1.4).
        let first_group = *searched_groups.first()?;
        return options.iter().find(|o| o.group == first_group);
    }
    for &g in searched_groups {
        if let Some(o) = options.iter().find(|o| o.group == g && o.field == key) {
            return Some(o);
        }
        if let Some(o) = options.iter().find(|o| o.group == g && o.long == key) {
            return Some(o);
        }
        if key.chars().count() == 1 {
            let ch = key.chars().next().expect("1 char");
            if let Some(o) = options.iter().find(|o| o.group == g && o.short == Some(ch)) {
                return Some(o);
            }
        }
    }
    None
}

/// Probes the terminal width of stdin (`TIOCGWINSZ`) safely via `rustix` on
/// Unix (OQ2 (a), OQ3 (a)), returning `80` when stdin is not a terminal or on
/// Windows/AIX.
#[must_use]
pub fn terminal_columns() -> usize {
    #[cfg(all(unix, not(target_os = "aix")))]
    {
        let stdin = rustix::stdio::stdin();
        if let Ok(ws) = rustix::termios::tcgetwinsize(stdin)
            && ws.ws_col > 0
        {
            return usize::from(ws.ws_col);
        }
        80
    }
    #[cfg(not(all(unix, not(target_os = "aix"))))]
    {
        80
    }
}

/// Renders go-flags v1.5.0 help output (`WriteHelp` bytes) for the given
/// `argv0`, groups, options, default-literal provider, and terminal width
/// (spec 21 §4.1.6, OQ3 (a)).
///
/// When `after_parse` is `false` (an INI parse error in step 6 before
/// `parser.Parse()` has run), go-flags has not yet populated default literals
/// or added the `Help Options` group (`go-flags@v1.5.0/parser.go`).
#[must_use]
pub fn render_help(
    argv0: &str,
    groups: &[GroupSpec],
    options: &[OptSpec],
    is_windows: bool,
    terminal_cols: usize,
    after_parse: bool,
    default_literal: &dyn Fn(&OptSpec) -> String,
) -> Vec<u8> {
    let cols = if terminal_cols == 0 {
        80
    } else {
        terminal_cols
    };
    let app_name = path_base(argv0);

    let base = |spec: &OptSpec| -> String {
        if is_windows {
            let short = match spec.short {
                Some(c) => format!("/{c}, "),
                None => "    ".to_string(),
            };
            format!("  {short}/{}", spec.long)
        } else {
            let short = match spec.short {
                Some(c) => format!("-{c}, "),
                None => "    ".to_string(),
            };
            format!("  {short}--{}", spec.long)
        }
    };
    let prefix = |spec: &OptSpec| -> String {
        let marker = if spec.kind.is_bool() {
            ""
        } else if is_windows {
            ":"
        } else {
            "="
        };
        format!("{}{marker}", base(spec))
    };

    let help_prefixes: &[&str] = if is_windows {
        &["  /?", "  /h, /help"]
    } else {
        &["  -h, --help"]
    };

    // Match go-flags v1.5.0 `alignmentInfo.descriptionStart() + paddingBeforeOption`
    // (`help.go:24-45, 188`): the description column depends only on `max_long_len`
    // and `has_short`, NOT on whether Windows uses `/` (1 byte) vs POSIX `--` (2 bytes).
    // On Windows this leaves 2 spaces after the longest `/...:` prefix (column 47 on
    // both POSIX and Windows).
    let max_long_len = options
        .iter()
        .map(|o| o.long.chars().count())
        .chain(after_parse.then_some(4)) // "help"
        .max()
        .unwrap_or(0);
    let has_short = after_parse || options.iter().any(|o| o.short.is_some());
    let mut desc_start = max_long_len.saturating_add(2); // distanceBetweenOptionAndDescription
    if has_short {
        desc_start = desc_start.saturating_add(2);
    }
    if max_long_len > 0 {
        desc_start = desc_start.saturating_add(4);
    }
    let column = desc_start.saturating_add(2); // paddingBeforeOption

    let mut out = Vec::with_capacity(4096);
    out.extend_from_slice(b"Usage:\n");
    out.extend_from_slice(format!("  {app_name} [OPTIONS]\n").as_bytes());

    for (g_idx, grp) in groups.iter().enumerate() {
        out.extend_from_slice(format!("\n{}:\n", grp.name).as_bytes());
        for spec in options.iter().filter(|o| o.group == g_idx) {
            let def = if !after_parse || spec.hide_default {
                String::new()
            } else {
                default_literal(spec)
            };
            let text = if def.is_empty() {
                spec.description.to_string()
            } else {
                format!("{} (default: {def})", spec.description)
            };
            push_help_entry(&mut out, &prefix(spec), &text, column, cols);
        }
    }

    if after_parse {
        out.extend_from_slice(b"\nHelp Options:\n");
        for hp in help_prefixes {
            push_help_entry(&mut out, hp, "Show this help message", column, cols);
        }
    }
    out
}

fn push_help_entry(
    out: &mut Vec<u8>,
    prefix: &str,
    description: &str,
    column: usize,
    terminal_columns: usize,
) {
    let width = terminal_columns.saturating_sub(column);
    out.extend_from_slice(prefix.as_bytes());
    let pad = column.saturating_sub(prefix.chars().count()).max(1);
    out.resize(out.len() + pad, b' ');
    let indent = vec![b' '; column];
    out.extend_from_slice(&wrap_text(description.as_bytes(), width, &indent));
    out.push(b'\n');
}

/// go-flags `wrapText` (`help.go:110-164`).
fn wrap_text(s: &[u8], width: usize, prefix: &[u8]) -> Vec<u8> {
    let l = width.max(10);
    let mut ret = Vec::new();
    for raw in s.split(|&b| b == b'\n') {
        let mut retline = Vec::new();
        let mut line = go_trim_space_bytes(raw);
        while line.len() > l {
            let (pos, suffix): (usize, &[u8]) = match line[..l].iter().rposition(|&b| b == b' ') {
                Some(pos) => (pos, b""),
                None => (l - 1, b"-\n"),
            };
            if !retline.is_empty() {
                retline.push(b'\n');
                retline.extend_from_slice(prefix);
            }
            retline.extend_from_slice(go_trim_space_bytes(&line[..pos]));
            retline.extend_from_slice(suffix);
            line = go_trim_space_bytes(&line[pos..]);
        }
        if !line.is_empty() {
            if !retline.is_empty() {
                retline.push(b'\n');
                retline.extend_from_slice(prefix);
            }
            retline.extend_from_slice(line);
        }
        if !ret.is_empty() {
            ret.push(b'\n');
            if !retline.is_empty() {
                ret.extend_from_slice(prefix);
            }
        }
        ret.extend_from_slice(&retline);
    }
    ret
}

fn go_trim_space_bytes(mut b: &[u8]) -> &[u8] {
    let edge_char = |bytes: &[u8], front: bool| -> Option<char> {
        (1..=bytes.len().min(4)).find_map(|n| {
            let part = if front {
                &bytes[..n]
            } else {
                &bytes[bytes.len() - n..]
            };
            let text = std::str::from_utf8(part).ok()?;
            let mut chars = text.chars();
            let c = if front {
                chars.next()
            } else {
                chars.next_back()
            }?;
            chars.next().is_none().then_some(c)
        })
    };
    while let Some(c) = edge_char(b, true).filter(|c| c.is_whitespace()) {
        b = &b[c.len_utf8()..];
    }
    while let Some(c) = edge_char(b, false).filter(|c| c.is_whitespace()) {
        b = &b[..b.len() - c.len_utf8()];
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Brand, Config, GROUPS, OPTIONS};

    #[test]
    fn windows_optstyle_and_help_format() {
        let mut cfg = Config::defaults(
            "C:\\Users\\A\\AppData\\Local\\Dcr-purse",
            Brand::DcrPurse,
            true,
        );
        let args: Vec<String> = ["/testnet", "/C:C:\\alt.conf", "/gaplimit:33", "--simnet"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let rem = parse_cli(&args, &OPTIONS, true, &mut cfg).unwrap();
        assert!(rem.is_empty());
        assert!(cfg.test_net);
        assert!(cfg.sim_net);
        assert_eq!(cfg.config_file.value, "C:\\alt.conf");
        assert_eq!(cfg.gap_limit, 33);

        let help_err = parse_cli(&["/?".to_string()], &OPTIONS, true, &mut cfg).unwrap_err();
        assert_eq!(help_err, CliParseError::HelpRequested);

        let help = String::from_utf8(render_help(
            "dcr-purse.exe",
            &GROUPS,
            &OPTIONS,
            true,
            80,
            true,
            &|_| String::new(),
        ))
        .unwrap();
        assert!(help.contains("  /C, /configfile:"));
        assert!(help.contains("  /? "));
        assert!(help.contains("  /h, /help "));
        // go-flags v1.5.0 keeps column 47 on Windows as well as POSIX, leaving
        // two spaces after `/ticketbuyer.balancetomaintainabsolute:` (45 cols).
        assert!(
            help.contains("      /ticketbuyer.balancetomaintainabsolute:  Amount"),
            "unexpected Windows column alignment:\n{help}"
        );
    }
}
