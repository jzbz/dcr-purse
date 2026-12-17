// Copyright (c) 2015-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Interactive terminal prompts for wallet creation and unlocking, porting
//! dcrwallet's `internal/prompt/prompt.go` and `walletsetup.go:promptHDPublicKey`.
//!
//! # Deliberate divergences from Go dcrwallet (Phase 8 OQ5 (a))
//!
//! - **`PassPrompt` on non-terminal EOF (spec 21 quirk 14):** Go swallows
//!   `io.EOF` when stdin is not a terminal and loops forever on an empty pipe.
//!   [`pass_prompt`] returns [`PromptError::Eof`] when 0 bytes are read at EOF
//!   (still accepting a final non-empty passphrase line without a trailing
//!   newline, and returning [`PromptError::Eof`] on any subsequent read).
//! - **Existing seed prompt on EOF:** Go's `bufio.Scanner` loop silently treats
//!   an immediate EOF as an empty line and spins forever printing `"Invalid seed
//!   specified..."`. [`seed`] returns [`PromptError::Eof`] when EOF arrives
//!   before any line is entered.
//! - **Terminal echo restoration:** Unix uses safe `rustix::termios` with an
//!   RAII `Drop` guard plus [`restore_terminal_echo`] so Ctrl-C always restores
//!   echo; Windows uses `readpass::from_tty`.

mod term;

use std::collections::HashSet;
use std::fmt;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use dcroxide_chaincfg::Params;
use purse_hdkeychain::ExtendedKey;
use purse_seed::walletseed::{
    MAX_SEED_BYTES, MIN_SEED_BYTES, OsRandom, RECOMMENDED_SEED_LEN, RandomSource,
    decode_user_input, encode_mnemonic_slice, generate_random_seed_with, go_hex_decode,
};
use purse_seed::{SecretBytes, SeedErrorExt as _};
use zeroize::Zeroizing;

pub use term::restore_terminal_echo;

/// Minimum seed length in bits (`128`).
const MIN_SEED_BITS: usize = 128;
/// Maximum seed length in bits (`512`).
const MAX_SEED_BITS: usize = 512;
/// Seconds in one day (`86_400`), matching Go's `time.Hour * 24`.
const SECONDS_PER_DAY: i64 = 86_400;

/// Error returned by interactive prompt functions.
#[derive(Debug)]
pub enum PromptError {
    /// Clean EOF on input (Go's `io.EOF`). Optional prompts (`birthday`,
    /// `imported_accounts` account-name prompt) convert this to default answers
    /// in the wallet creation wizard.
    Eof,
    /// Unexpected EOF in the middle of a multi-step prompt (Go's
    /// `io.ErrUnexpectedEOF`, e.g. EOF while waiting for an account's xpub).
    UnexpectedEof,
    /// Underlying I/O error reading from input or writing prompts.
    Io(io::Error),
    /// Random seed generation failed.
    SeedGen(String),
}

impl PromptError {
    /// Returns `true` when the error is clean EOF (`io.EOF`), distinct from
    /// [`PromptError::UnexpectedEof`].
    #[must_use]
    pub const fn is_eof(&self) -> bool {
        matches!(self, Self::Eof)
    }
}

impl fmt::Display for PromptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Eof => f.write_str("EOF"),
            Self::UnexpectedEof => f.write_str("unexpected EOF"),
            Self::Io(err) => write!(f, "{err}"),
            Self::SeedGen(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PromptError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for PromptError {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            Self::Eof
        } else {
            Self::Io(err)
        }
    }
}

/// Result of [`birthday`]: either a UTC midnight Unix timestamp, a block height,
/// or no explicit birthday.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BirthdayChoice {
    /// User declined to specify a birthday (`""`, `"n"`, `"no"`).
    None,
    /// User entered a `YYYY-MM-DD` UTC date (Unix timestamp at `00:00:00 UTC`).
    Time(i64),
    /// User entered a block height (`uint32`).
    Height(u32),
}

/// Custom TTY password reader callback injected by tests.
type TtyPasswordReader = Box<dyn FnMut() -> io::Result<Zeroizing<Vec<u8>>> + Send>;

/// Injectable I/O, terminal, clock, and RNG environment for prompt functions.
///
/// Use [`PromptIo::stdio`] for live interactive execution, or
/// [`PromptIo::buffered`] in tests and scripted transcripts.
pub struct PromptIo<R = BufReader<io::Stdin>, W = io::Stdout> {
    reader: R,
    writer: W,
    is_tty: bool,
    now_unix: Box<dyn Fn() -> i64 + Send>,
    rng: Box<dyn RandomSource + Send>,
    tty_password_override: Option<TtyPasswordReader>,
}

impl PromptIo<BufReader<io::Stdin>, io::Stdout> {
    /// Constructs a live [`PromptIo`] bound to `stdin`, `stdout`, the system
    /// clock, and OS randomness.
    #[must_use]
    pub fn stdio() -> Self {
        let is_tty = io::stdin().is_terminal();
        Self {
            reader: BufReader::new(io::stdin()),
            writer: io::stdout(),
            is_tty,
            now_unix: Box::new(system_now_unix),
            rng: Box::new(OsRandom),
            tty_password_override: None,
        }
    }
}

impl<R: BufRead, W: Write> PromptIo<R, W> {
    /// Constructs a non-TTY [`PromptIo`] over arbitrary buffered input and
    /// output streams (using system time and OS randomness by default).
    #[must_use]
    pub fn buffered(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            is_tty: false,
            now_unix: Box::new(system_now_unix),
            rng: Box::new(OsRandom),
            tty_password_override: None,
        }
    }

    /// Overrides whether input is treated as an interactive terminal.
    #[must_use]
    pub fn with_tty(mut self, is_tty: bool) -> Self {
        self.is_tty = is_tty;
        self
    }

    /// Overrides the clock (`Unix` seconds) used for birthday validation.
    #[must_use]
    pub fn with_clock(mut self, now_unix: impl Fn() -> i64 + Send + 'static) -> Self {
        self.now_unix = Box::new(now_unix);
        self
    }

    /// Overrides the random source used to generate new wallet seeds.
    #[must_use]
    pub fn with_rng(mut self, rng: impl RandomSource + Send + 'static) -> Self {
        self.rng = Box::new(rng);
        self
    }

    /// Injects a custom TTY password reader (used in tests to exercise the
    /// interactive TTY branch without a real PTY).
    #[must_use]
    pub fn with_tty_password_reader(
        mut self,
        f: impl FnMut() -> io::Result<Zeroizing<Vec<u8>>> + Send + 'static,
    ) -> Self {
        self.tty_password_override = Some(Box::new(f));
        self
    }

    /// Returns a shared reference to the underlying writer.
    #[must_use]
    pub fn writer(&self) -> &W {
        &self.writer
    }

    /// Returns a mutable reference to the underlying writer.
    pub fn writer_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Consumes the [`PromptIo`] and returns its inner `(reader, writer)`.
    #[must_use]
    pub fn into_inner(self) -> (R, W) {
        (self.reader, self.writer)
    }

    /// Current Unix timestamp in seconds from the configured clock.
    #[must_use]
    pub fn now_unix(&self) -> i64 {
        (self.now_unix)()
    }

    /// Writes `s` to the output stream and flushes immediately so interactive
    /// prompts appear before blocking for input.
    pub fn print(&mut self, s: &str) -> Result<(), PromptError> {
        self.writer.write_all(s.as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    /// Writes `s` followed by `\n` to the output stream and flushes.
    pub fn println(&mut self, s: &str) -> Result<(), PromptError> {
        self.writer.write_all(s.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()?;
        Ok(())
    }

    /// Reads a line matching Go's `bufio.Reader.ReadString('\n')`: returns
    /// [`PromptError::Eof`] if EOF is encountered before a `\n` delimiter.
    fn read_string_lf(&mut self) -> Result<String, PromptError> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 || !line.ends_with('\n') {
            return Err(PromptError::Eof);
        }
        Ok(line)
    }

    /// Reads one line matching Go's `bufio.Scanner.Scan()`: returns `Ok(None)`
    /// at EOF (0 bytes read), otherwise strips a single trailing `\n` (and
    /// optional preceding `\r`).
    fn scan_line(&mut self) -> Result<Option<String>, PromptError> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        }
        Ok(Some(line))
    }

    /// Reads a password line from TTY (no-echo) or buffered stream (non-TTY).
    ///
    /// Returns `(bytes, printed_newline)`. On non-TTY EOF with 0 bytes read,
    /// returns [`PromptError::Eof`] (fixing Go quirk 14 per Phase 8 OQ5 (a)).
    fn read_password_raw(&mut self) -> Result<(Zeroizing<Vec<u8>>, bool), PromptError> {
        if self.is_tty {
            if let Some(ref mut f) = self.tty_password_override {
                let bytes = f()?;
                return Ok((bytes, false));
            }
            let tty = term::read_password_from_tty()?;
            return Ok((tty.bytes, tty.printed_newline));
        }

        let mut buf = Zeroizing::new(Vec::new());
        let n = self.reader.read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Err(PromptError::Eof);
        }
        Ok((buf, false))
    }
}

/// Prompts for an existing hexadecimal wallet seed (Go's `prompt.ProvideSeed`).
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF or [`PromptError::Io`] on I/O failure.
pub fn provide_seed<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
) -> Result<SecretBytes, PromptError> {
    loop {
        io.print("Enter existing wallet seed: ")?;
        let line = io.read_string_lf()?;
        let seed_str = line.trim().to_lowercase();
        if let Ok(seed) = go_hex_decode(seed_str.as_bytes())
            && seed.len() >= MIN_SEED_BYTES
            && seed.len() <= MAX_SEED_BYTES
        {
            return Ok(seed);
        }
        io.println(&format!(
            "Invalid seed specified.  Must be a hexadecimal value that is at least \
             {MIN_SEED_BITS} bits and at most {MAX_SEED_BITS} bits"
        ))?;
    }
}

/// Prompts for the wallet's private passphrase (Go's
/// `prompt.ProvidePrivPassphrase`).
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF or [`PromptError::Io`] on I/O failure.
pub fn provide_priv_passphrase<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
) -> Result<Zeroizing<Vec<u8>>, PromptError> {
    loop {
        io.print("Enter the private passphrase of your wallet: ")?;
        let (pass, printed_nl) = io.read_password_raw()?;
        if !printed_nl {
            io.print("\n")?;
        }
        let trimmed = trim_bytes_space(&pass);
        if trimmed.is_empty() {
            continue;
        }
        return Ok(trimmed);
    }
}

/// Prompts the user with `prefix`, valid responses, and optional default entry
/// (Go's `promptList`).
///
/// Repeats until one of `valid_responses` is entered (case-insensitive).
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF or [`PromptError::Io`] on I/O failure.
pub fn prompt_list<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
    prefix: &str,
    valid_responses: &[&str],
    default_entry: &str,
) -> Result<String, PromptError> {
    let valid_strings = valid_responses.join("/");
    let prompt = if default_entry.is_empty() {
        format!("{prefix} ({valid_strings}): ")
    } else {
        format!("{prefix} ({valid_strings}) [{default_entry}]: ")
    };

    loop {
        io.print(&prompt)?;
        let line = io.read_string_lf()?;
        let mut reply = line.trim().to_lowercase();
        if reply.is_empty() {
            reply = default_entry.to_string();
        }
        if valid_responses.contains(&reply.as_str()) {
            return Ok(reply);
        }
    }
}

/// Prompts the user for a boolean yes/no answer (Go's `promptListBool`).
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF or [`PromptError::Io`] on I/O failure.
pub fn prompt_list_bool<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
    prefix: &str,
    default_entry: &str,
) -> Result<bool, PromptError> {
    let valid = ["n", "no", "y", "yes"];
    let response = prompt_list(io, prefix, &valid, default_entry)?;
    Ok(response == "yes" || response == "y")
}

/// Prompts for a passphrase with optional confirmation (Go's
/// `prompt.PassPrompt`).
///
/// Fixes Go quirk 14 (Phase 8 OQ5 (a)): returns [`PromptError::Eof`] on
/// non-terminal EOF instead of spinning infinitely.
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF or [`PromptError::Io`] on I/O failure.
pub fn pass_prompt<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
    prefix: &str,
    confirm: bool,
) -> Result<Zeroizing<Vec<u8>>, PromptError> {
    let prompt = format!("{prefix}: ");
    loop {
        io.print(&prompt)?;
        let (raw_pass, printed_nl) = io.read_password_raw()?;
        if !printed_nl {
            io.print("\n")?;
        }
        let pass = trim_bytes_space(&raw_pass);
        if pass.is_empty() {
            continue;
        }
        if !confirm {
            return Ok(pass);
        }

        io.print("Confirm passphrase: ")?;
        let (raw_confirm, confirm_nl) = io.read_password_raw()?;
        if !confirm_nl {
            io.print("\n")?;
        }
        let confirmed = trim_bytes_space(&raw_confirm);
        if pass.as_slice() != confirmed.as_slice() {
            io.println("The entered passphrases do not match")?;
            continue;
        }
        return Ok(pass);
    }
}

/// Prompts for a new wallet's private passphrase (Go's `prompt.PrivatePass`).
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF or [`PromptError::Io`] on I/O failure.
pub fn private_pass<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
    config_pass: &[u8],
) -> Result<Zeroizing<Vec<u8>>, PromptError> {
    if !config_pass.is_empty() {
        let use_existing = prompt_list_bool(
            io,
            "Use the existing configured private passphrase for wallet encryption?",
            "no",
        )?;
        if use_existing {
            return Ok(Zeroizing::new(config_pass.to_vec()));
        }
    }
    pass_prompt(io, "Enter the private passphrase for your new wallet", true)
}

/// Prompts for whether to add an additional public encryption passphrase (Go's
/// `prompt.PublicPass`).
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF or [`PromptError::Io`] on I/O failure.
pub fn public_pass<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
    priv_pass: &[u8],
    default_pub_passphrase: &[u8],
    config_pub_pass: &[u8],
) -> Result<Zeroizing<Vec<u8>>, PromptError> {
    let use_pub_pass = prompt_list_bool(
        io,
        "Do you want to add an additional layer of encryption for public data?",
        "no",
    )?;
    if !use_pub_pass {
        return Ok(Zeroizing::new(default_pub_passphrase.to_vec()));
    }

    if !config_pub_pass.is_empty() && config_pub_pass != default_pub_passphrase {
        let use_existing = prompt_list_bool(
            io,
            "Use the existing configured public passphrase for encryption of public data?",
            "no",
        )?;
        if use_existing {
            return Ok(Zeroizing::new(config_pub_pass.to_vec()));
        }
    }

    let pub_pass = loop {
        let candidate = pass_prompt(io, "Enter the public passphrase for your new wallet", true)?;
        if candidate.as_slice() == priv_pass {
            let use_same = prompt_list_bool(
                io,
                "Are you sure want to use the same passphrase for public and private data?",
                "no",
            )?;
            if use_same {
                break candidate;
            }
            continue;
        }
        break candidate;
    };

    io.println("NOTE: Use the --walletpass option to configure your public passphrase.")?;
    Ok(pub_pass)
}

/// Prompts whether to use an existing seed or generate a fresh 32-byte seed
/// (Go's `prompt.Seed`).
///
/// Returns `(seed, imported)` where `imported` is `true` if the user supplied
/// an existing seed and `false` if a fresh random seed was generated.
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF, [`PromptError::Io`] on I/O failure, or
/// [`PromptError::SeedGen`] if the random source fails.
pub fn seed<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
) -> Result<(SecretBytes, bool), PromptError> {
    let use_user_seed = prompt_list_bool(
        io,
        "Do you have an existing wallet seed you want to use?",
        "no",
    )?;
    if !use_user_seed {
        let generated = generate_random_seed_with(RECOMMENDED_SEED_LEN, io.rng.as_mut())
            .map_err(|err| PromptError::SeedGen(err.to_string()))?;
        let words = encode_mnemonic_slice(generated.as_bytes());

        io.println("Your wallet generation seed is:")?;
        for (i, word) in words.iter().enumerate() {
            io.print(&format!("{word} "))?;
            if i.saturating_add(1).is_multiple_of(6) {
                io.print("\n")?;
            }
        }

        let hex_seed = Zeroizing::new(encode_hex_lower(generated.as_bytes()));
        io.print(&format!("\n\nHex: {}\n", hex_seed.as_str()))?;
        io.println(
            "IMPORTANT: Keep the seed in a safe place as you\n\
             will NOT be able to restore your wallet without it.",
        )?;
        io.println(
            "Please keep in mind that anyone who has access\n\
             to the seed can also restore your wallet thereby\n\
             giving them access to all your funds, so it is\n\
             imperative that you keep it in a secure location.",
        )?;

        loop {
            io.print(
                "Once you have stored the seed in a safe and secure location, \
                 enter \"OK\" to continue: ",
            )?;
            let confirm = io.read_string_lf()?;
            let trimmed = confirm.trim().trim_matches('"');
            if trimmed.eq_ignore_ascii_case("OK") {
                break;
            }
        }
        return Ok((generated, false));
    }

    loop {
        io.print("Enter existing wallet seed (follow seed words with additional blank line): ")?;

        let mut seed_str = Zeroizing::new(String::new());
        let mut first_line = true;
        let mut got_any_line = false;

        while let Some(line) = io.scan_line()? {
            got_any_line = true;
            if line.is_empty() {
                break;
            }
            if first_line {
                if go_hex_decode(line.as_bytes()).is_ok() {
                    *seed_str = line;
                    break;
                }
                first_line = false;
            }
            seed_str.push(' ');
            seed_str.push_str(&line);
        }

        if !got_any_line {
            return Err(PromptError::Eof);
        }

        let mut trimmed = Zeroizing::new(collapse_space(seed_str.trim()));
        let word_count = trimmed.matches(' ').count().saturating_add(1);

        let decoded: Result<SecretBytes, ()> = if word_count == 1 {
            if !trimmed.len().is_multiple_of(2) {
                let mut padded =
                    Zeroizing::new(String::with_capacity(trimmed.len().saturating_add(1)));
                padded.push('0');
                padded.push_str(&trimmed);
                trimmed = padded;
            }
            match go_hex_decode(trimmed.as_bytes()) {
                Ok(s) => Ok(s),
                Err(err) => {
                    io.println(&format!("Input error: {err}"))?;
                    Err(())
                }
            }
        } else {
            match decode_user_input(&trimmed) {
                Ok(s) => Ok(s),
                Err(err) => {
                    let rendered = err.render_zeroizing(purse_errors::separator());
                    io.println(&format!("Input error: {}", rendered.as_str()))?;
                    Err(())
                }
            }
        };

        match decoded {
            Ok(s) if s.len() >= MIN_SEED_BYTES && s.len() <= MAX_SEED_BYTES => {
                let hex_seed = Zeroizing::new(encode_hex_lower(s.as_bytes()));
                io.print(&format!(
                    "\nSeed input successful. \nHex: {}\n",
                    hex_seed.as_str()
                ))?;
                return Ok((s, true));
            }
            _ => {
                io.println(&format!(
                    "Invalid seed specified.  Must be a word seed (usually 33 words) \
                     using the PGP wordlist or hexadecimal value that is at least \
                     {MIN_SEED_BITS} bits and at most {MAX_SEED_BITS} bits"
                ))?;
            }
        }
    }
}

/// Prompts for an optional wallet birthday date (`YYYY-MM-DD`) or block height
/// (Go's `prompt.Birthday`).
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF (callers may convert this to default
/// `BirthdayChoice::None`) or [`PromptError::Io`] on I/O failure.
pub fn birthday<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
) -> Result<BirthdayChoice, PromptError> {
    loop {
        io.print(
            "Do you have a wallet birthday we should rescan from? \
             (enter date as YYYY-MM-DD, or a block number, or 'no') [no]: ",
        )?;
        let line = io.read_string_lf()?;
        let reply = line.trim();
        match reply.to_lowercase().as_str() {
            "" | "n" | "no" => return Ok(BirthdayChoice::None),
            "y" | "yes" => continue,
            _ => {}
        }

        // Go's `strconv.ParseUint(reply, 10, 32)` accepts only ASCII digits.
        if !reply.is_empty()
            && reply.bytes().all(|b| b.is_ascii_digit())
            && let Ok(height) = reply.parse::<u32>()
        {
            io.println(&format!("Using birthday block {height}."))?;
            return Ok(BirthdayChoice::Height(height));
        }

        match parse_yyyy_mm_dd(reply) {
            Err(err) => {
                io.println(&format!("Unable to parse date: {err}"))?;
                continue;
            }
            Ok((year, month, day, unix_ts)) => {
                if io.now_unix().saturating_sub(unix_ts) < SECONDS_PER_DAY {
                    io.println(
                        "Birthday cannot be in the future or too close (one day) to the present.",
                    )?;
                    continue;
                }
                io.println(&format!(
                    "Using birthday time {year:04}-{month:02}-{day:02} 00:00:00 +0000 UTC."
                ))?;
                return Ok(BirthdayChoice::Time(unix_ts));
            }
        }
    }
}

/// Prompts for additional watching-only xpub accounts to import at wallet
/// creation (Go's `prompt.ImportedAccounts`).
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF at the account-name prompt,
/// [`PromptError::UnexpectedEof`] on EOF while waiting for an account's xpub,
/// or [`PromptError::Io`] on I/O failure.
pub fn imported_accounts<R: BufRead, W: Write>(
    io: &mut PromptIo<R, W>,
    params: &Params,
) -> Result<Vec<(String, ExtendedKey)>, PromptError> {
    let mut accounts = HashSet::new();
    accounts.insert("default".to_string());

    let mut result = Vec::new();
    loop {
        io.print(
            "Do you have an additional account to import from an extended public key? \
             (enter account name, or 'no') [no]: ",
        )?;
        let line = io.read_string_lf()?;
        let reply = line.trim();
        match reply.to_lowercase().as_str() {
            "" | "n" | "no" => return Ok(result),
            "y" | "yes" => continue,
            _ => {}
        }

        let account = reply.to_string();
        if accounts.contains(&account) {
            io.println(&format!(
                "Account {} is already defined",
                go_quote(&account)
            ))?;
            continue;
        }

        io.print(&format!(
            "Enter extended public key for account {}: ",
            go_quote(&account)
        ))?;
        let xpub_line = match io.read_string_lf() {
            Ok(l) => l,
            Err(PromptError::Eof) => return Err(PromptError::UnexpectedEof),
            Err(err) => return Err(err),
        };
        let xpub_str = xpub_line.trim();
        let xpub = match ExtendedKey::new_key_from_string(xpub_str, params) {
            Ok(k) => k,
            Err(err) => {
                io.println(&format!("Failed to decode extended key: {err}"))?;
                continue;
            }
        };
        if xpub.is_private() {
            io.println("Extended key is a private key (not neutered)")?;
            continue;
        }

        io.println(&format!(
            "Importing account {} from extended public key",
            go_quote(&account)
        ))?;
        result.push((account.clone(), xpub));
        accounts.insert(account);
    }
}

/// Prompts for an HD wallet extended public key (Go's
/// `walletsetup.go:promptHDPublicKey`).
///
/// # Errors
///
/// Returns [`PromptError::Eof`] on EOF or [`PromptError::Io`] on I/O failure.
pub fn hd_public_key<R: BufRead, W: Write>(io: &mut PromptIo<R, W>) -> Result<String, PromptError> {
    io.print("Enter HD wallet public key: ")?;
    let line = io.read_string_lf()?;
    Ok(line.trim().to_string())
}

/// Trims leading and trailing Unicode whitespace from `bytes` (matching Go's
/// `bytes.TrimSpace`) and returns a zeroized copy.
fn trim_bytes_space(bytes: &[u8]) -> Zeroizing<Vec<u8>> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Zeroizing::new(s.trim().as_bytes().to_vec()),
        Err(_) => {
            // Fall back to ASCII whitespace trimming if non-UTF-8 bytes were
            // entered.
            let is_ws = |b: &u8| matches!(b, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ');
            let start = bytes.iter().position(|b| !is_ws(b)).unwrap_or(bytes.len());
            let end = bytes
                .iter()
                .rposition(|b| !is_ws(b))
                .map_or(start, |i| i.saturating_add(1));
            Zeroizing::new(bytes[start..end].to_vec())
        }
    }
}

/// Replaces any repeated whitespace runs with a single ASCII space (Go's
/// `collapseSpace`).
fn collapse_space(input: &str) -> String {
    let mut white_space = false;
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        if c.is_whitespace() {
            if !white_space {
                out.push(' ');
            }
            white_space = true;
        } else {
            out.push(c);
            white_space = false;
        }
    }
    out
}

/// Lowercase hex encoding matching Go's `%x`.
fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    out
}

/// Formats a Go `%q` double-quoted string for printable UTF-8 text.
fn go_quote(s: &str) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(s.len().saturating_add(2));
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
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
            c if u32::from(c) <= 0xffff => {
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

/// Parses an exact `YYYY-MM-DD` UTC calendar date matching Go's
/// `time.Parse("2006-01-02", s)`, returning `(year, month, day, unix_seconds)`.
fn parse_yyyy_mm_dd(s: &str) -> Result<(i32, u32, u32, i64), String> {
    let b = s.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b[0..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
        || !b[8..10].iter().all(u8::is_ascii_digit)
    {
        return Err(format!(
            "parsing time {} as \"2006-01-02\": cannot parse {} as \"2006\"",
            go_quote(s),
            go_quote(s)
        ));
    }
    let year: i32 = s[0..4].parse().map_err(|_| "invalid year".to_string())?;
    let month: u32 = s[5..7].parse().map_err(|_| "invalid month".to_string())?;
    let day: u32 = s[8..10].parse().map_err(|_| "invalid day".to_string())?;
    if !(1..=12).contains(&month) {
        return Err(format!("parsing time {}: month out of range", go_quote(s)));
    }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return Err(format!("parsing time {}: day out of range", go_quote(s)));
    }
    let days = days_from_civil(year, month, day);
    let unix_ts = days.saturating_mul(SECONDS_PER_DAY);
    Ok((year, month, day, unix_ts))
}

fn is_leap_year(year: i32) -> bool {
    (year.rem_euclid(4) == 0 && year.rem_euclid(100) != 0) || year.rem_euclid(400) == 0
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Converts proleptic Gregorian `(year, month, day)` to days since `1970-01-01`
/// (Howard Hinnant's civil-from-days algorithm).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year).saturating_sub(if month <= 2 { 1 } else { 0 });
    let m = i64::from(month);
    let d = i64::from(day);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400); // [0, 399]
    let mp = if m > 2 {
        m.saturating_sub(3)
    } else {
        m.saturating_add(9)
    }; // [0, 11]
    let doy = mp
        .saturating_mul(153)
        .saturating_add(2)
        .div_euclid(5)
        .saturating_add(d)
        .saturating_sub(1); // [0, 365]
    let doe = yoe
        .saturating_mul(365)
        .saturating_add(yoe.div_euclid(4))
        .saturating_sub(yoe.div_euclid(100))
        .saturating_add(doy); // [0, 146096]
    era.saturating_mul(146_097)
        .saturating_add(doe)
        .saturating_sub(719_468)
}

fn system_now_unix() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(err) => i64::try_from(err.duration().as_secs())
            .unwrap_or(i64::MAX)
            .saturating_neg(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use dcroxide_chaincfg::simnet_params;
    use purse_hdkeychain::ExtendedKey;
    use purse_seed::walletseed::{RandomSourceError, encode_mnemonic};

    use super::*;

    fn mk_io(input: &str) -> PromptIo<Cursor<Vec<u8>>, Vec<u8>> {
        PromptIo::buffered(Cursor::new(input.as_bytes().to_vec()), Vec::new())
    }

    fn output_str(io: PromptIo<Cursor<Vec<u8>>, Vec<u8>>) -> String {
        String::from_utf8(io.into_inner().1).expect("utf-8 prompt output")
    }

    #[test]
    fn prompt_list_bool_defaults_and_retries() {
        let mut io = mk_io("maybe\n\n");
        let got = prompt_list_bool(&mut io, "Question?", "no").unwrap();
        assert!(!got);
        let out = output_str(io);
        assert_eq!(
            out,
            "Question? (n/no/y/yes) [no]: Question? (n/no/y/yes) [no]: "
        );

        let mut io = mk_io("YES\n");
        assert!(prompt_list_bool(&mut io, "Question?", "no").unwrap());
    }

    #[test]
    fn pass_prompt_mismatch_then_match_and_eof_does_not_spin() {
        let mut io = mk_io("\nsecret1\nsecret2\nsecret1\nsecret1\n");
        let got = pass_prompt(&mut io, "Enter pass", true).unwrap();
        assert_eq!(got.as_slice(), b"secret1");
        let out = output_str(io);
        assert_eq!(
            out,
            "Enter pass: \nEnter pass: \nConfirm passphrase: \n\
             The entered passphrases do not match\n\
             Enter pass: \nConfirm passphrase: \n"
        );

        // OQ5 (a) quirk 14 fix: empty EOF returns Eof cleanly without spinning.
        let mut io_eof = mk_io("");
        let err = pass_prompt(&mut io_eof, "Enter pass", true).unwrap_err();
        assert!(err.is_eof());
    }

    #[test]
    fn pass_prompt_tty_override_path() {
        let mut responses = vec![b"pw1".to_vec(), b"pw1".to_vec()].into_iter();
        let mut io = mk_io("").with_tty(true).with_tty_password_reader(move || {
            responses
                .next()
                .map(Zeroizing::new)
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"))
        });
        let got = pass_prompt(&mut io, "Enter pass", true).unwrap();
        assert_eq!(got.as_slice(), b"pw1");
    }

    #[test]
    fn private_and_public_pass_prompts_match_go_text() {
        let mut io = mk_io("y\n");
        let priv_p = private_pass(&mut io, b"cfgpriv").unwrap();
        assert_eq!(priv_p.as_slice(), b"cfgpriv");
        assert_eq!(
            output_str(io),
            "Use the existing configured private passphrase for wallet encryption? (n/no/y/yes) [no]: "
        );

        // Same passphrase warning matches Go's exact wording.
        let mut io = mk_io("yes\nsamepw\nsamepw\nno\ndiffpw\ndiffpw\n");
        let pub_p = public_pass(&mut io, b"samepw", b"public", b"public").unwrap();
        assert_eq!(pub_p.as_slice(), b"diffpw");
        let out = output_str(io);
        assert!(out.contains("Are you sure want to use the same passphrase for public and private data? (n/no/y/yes) [no]: "));
        assert!(
            out.ends_with(
                "NOTE: Use the --walletpass option to configure your public passphrase.\n"
            )
        );
    }

    #[test]
    fn seed_generated_and_existing_hex_and_mnemonic() {
        let fixed_seed = [0x11u8; 32];
        let mut io = mk_io("no\nnotok\n\"ok\"\n").with_rng(move |buf: &mut [u8]| {
            if buf.len() != fixed_seed.len() {
                return Err(RandomSourceError::new("unexpected len"));
            }
            buf.copy_from_slice(&fixed_seed);
            Ok(())
        });
        let (got, imported) = seed(&mut io).unwrap();
        assert!(!imported);
        assert_eq!(got.as_bytes(), &fixed_seed);
        let out = output_str(io);
        assert!(out.contains("Your wallet generation seed is:\n"));
        assert!(out.contains(&format!("\n\nHex: {}\n", "11".repeat(32))));

        // Existing hex seed (single line, no extra blank line needed).
        let hex_line = format!("yes\n{}\n", "22".repeat(32));
        let mut io = mk_io(&hex_line);
        let (got, imported) = seed(&mut io).unwrap();
        assert!(imported);
        assert_eq!(got.as_bytes(), &[0x22u8; 32]);
        assert!(output_str(io).contains("\nSeed input successful. \nHex: "));

        // Existing 33-word mnemonic seed followed by blank line.
        let mnem = encode_mnemonic(&fixed_seed);
        let input = format!("yes\n{}\n\n", mnem.as_str());
        let mut io = mk_io(&input);
        let (got, imported) = seed(&mut io).unwrap();
        assert!(imported);
        assert_eq!(got.as_bytes(), &fixed_seed);

        // EOF during existing seed input fails cleanly instead of spinning.
        let mut io = mk_io("yes\n");
        let err = seed(&mut io).unwrap_err();
        assert!(err.is_eof());
    }

    #[test]
    fn birthday_date_height_and_validation() {
        // Clock fixed at 2026-06-15 00:00:00 UTC.
        let (_, _, _, now_2026) = parse_yyyy_mm_dd("2026-06-15").unwrap();
        assert_eq!(parse_yyyy_mm_dd("1970-01-01").unwrap().3, 0);
        assert_eq!(parse_yyyy_mm_dd("2024-02-29").unwrap().3, 19_782 * 86_400);
        assert!(parse_yyyy_mm_dd("2023-02-29").is_err());

        // Block height.
        let mut io = mk_io("12345\n").with_clock(move || now_2026);
        assert_eq!(birthday(&mut io).unwrap(), BirthdayChoice::Height(12345));
        assert!(output_str(io).contains("Using birthday block 12345.\n"));

        // Too-close date rejected, then valid date accepted.
        let mut io = mk_io("2026-06-15\n2020-01-01\n").with_clock(move || now_2026);
        let choice = birthday(&mut io).unwrap();
        let (_, _, _, ts_2020) = parse_yyyy_mm_dd("2020-01-01").unwrap();
        assert_eq!(choice, BirthdayChoice::Time(ts_2020));
        let out = output_str(io);
        assert!(
            out.contains(
                "Birthday cannot be in the future or too close (one day) to the present.\n"
            )
        );
        assert!(out.contains("Using birthday time 2020-01-01 00:00:00 +0000 UTC.\n"));
    }

    #[test]
    fn imported_accounts_checks_duplicate_private_and_unexpected_eof() {
        let params = simnet_params();
        let master = ExtendedKey::new_master(&[0x33u8; 32], &params).unwrap();
        let xpriv_str = master.string();
        let xpub_str = master.neuter().string();

        let input = format!(
            "default\nwatch1\n{}\nwatch1\n{}\nwatch1\nno\n",
            xpriv_str.as_str(),
            xpub_str.as_str()
        );
        let mut io = mk_io(&input);
        let accounts = imported_accounts(&mut io, &params).unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].0, "watch1");
        assert!(!accounts[0].1.is_private());
        let out = output_str(io);
        assert!(out.contains("Account \"default\" is already defined\n"));
        assert!(out.contains("Extended key is a private key (not neutered)\n"));
        assert!(out.contains("Importing account \"watch1\" from extended public key\n"));
        assert!(out.contains("Account \"watch1\" is already defined\n"));

        // EOF at xpub prompt yields UnexpectedEof (not Eof).
        let mut io = mk_io("watch2\n");
        let err = imported_accounts(&mut io, &params).unwrap_err();
        assert!(matches!(err, PromptError::UnexpectedEof));
    }
}
