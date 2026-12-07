// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Safe terminal echo control for no-echo passphrase prompts (Phase 8 OQ2 (a),
//! OQ5 (a)).
//!
//! On Unix this uses safe `rustix::termios` with a `Drop` guard and a process-
//! wide saved-termios slot so that even an asynchronous Ctrl-C shutdown
//! restores terminal echo via [`restore_terminal_echo`]. On Windows it
//! delegates TTY password reads to `readpass::from_tty`, whose RAII guard
//! restores `SetConsoleMode` on drop.

use zeroize::Zeroizing;

/// Result of reading a password from an interactive terminal.
pub(crate) struct TtyPassword {
    /// Raw password bytes before whitespace trimming (zeroized on drop).
    pub bytes: Zeroizing<Vec<u8>>,
    /// Whether the platform reader already echoed a trailing newline to stdout
    /// (true on Windows via `readpass::from_tty`, false on Unix).
    pub printed_newline: bool,
}

#[cfg(unix)]
mod imp {
    use std::io::{self, Read};
    use std::sync::Mutex;

    use rustix::termios::{LocalModes, OptionalActions, Termios, tcgetattr, tcsetattr};
    use zeroize::Zeroizing;

    use super::TtyPassword;

    /// Saved terminal attributes while a no-echo prompt is active so signal
    /// handlers / shutdown paths can call [`restore_terminal_echo`] before exit.
    static SAVED_TERMIOS: Mutex<Option<Termios>> = Mutex::new(None);

    struct EchoGuard {
        orig: Termios,
    }

    impl EchoGuard {
        fn disable_echo() -> io::Result<Self> {
            let stdin = io::stdin();
            let orig = tcgetattr(&stdin).map_err(io::Error::from)?;
            let mut no_echo = orig.clone();
            no_echo.local_modes.remove(LocalModes::ECHO);
            no_echo.local_modes.insert(LocalModes::ICANON);
            no_echo.local_modes.insert(LocalModes::ISIG);
            no_echo.local_modes.insert(LocalModes::ECHONL);
            // Actually clear ECHONL too so our caller prints the single `\n`
            // consistently, matching Go's `golang.org/x/term.ReadPassword`.
            no_echo.local_modes.remove(LocalModes::ECHONL);
            {
                let mut slot = SAVED_TERMIOS.lock().unwrap_or_else(|e| e.into_inner());
                *slot = Some(orig.clone());
            }
            if let Err(err) = tcsetattr(&stdin, OptionalActions::Now, &no_echo) {
                let mut slot = SAVED_TERMIOS.lock().unwrap_or_else(|e| e.into_inner());
                *slot = None;
                return Err(io::Error::from(err));
            }
            Ok(Self { orig })
        }
    }

    impl Drop for EchoGuard {
        fn drop(&mut self) {
            let stdin = io::stdin();
            let _ = tcsetattr(&stdin, OptionalActions::Now, &self.orig);
            let mut slot = SAVED_TERMIOS.lock().unwrap_or_else(|e| e.into_inner());
            *slot = None;
        }
    }

    /// Restores terminal echo if a no-echo passphrase prompt is currently
    /// active (e.g. when a signal terminates the daemon while a prompt thread
    /// is blocked on stdin). Safe and idempotent to call unconditionally.
    pub fn restore_terminal_echo() {
        let saved = {
            let mut slot = SAVED_TERMIOS.lock().unwrap_or_else(|e| e.into_inner());
            slot.take()
        };
        if let Some(orig) = saved {
            let stdin = io::stdin();
            let _ = tcsetattr(&stdin, OptionalActions::Now, &orig);
        }
    }

    /// Reads one line from the controlling Unix terminal with echo disabled.
    ///
    /// Matches Go's `golang.org/x/term.ReadPassword` line-reading behavior:
    /// reads byte-by-byte until `\n`, `\r`, or EOF (returning `UnexpectedEof`
    /// on pure EOF with zero bytes read).
    pub(crate) fn read_password_from_tty() -> io::Result<TtyPassword> {
        let _guard = EchoGuard::disable_echo()?;
        let mut stdin = io::stdin().lock();
        let mut buf = Zeroizing::new(Vec::new());
        let mut byte = [0u8; 1];
        loop {
            match stdin.read(&mut byte) {
                Ok(0) => {
                    if buf.is_empty() {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF"));
                    }
                    break;
                }
                Ok(_) => match byte[0] {
                    b'\n' => break,
                    b'\r' => continue,
                    b => buf.push(b),
                },
                Err(err) => return Err(err),
            }
        }
        Ok(TtyPassword {
            bytes: buf,
            printed_newline: false,
        })
    }
}

#[cfg(windows)]
mod imp {
    use std::io;

    use zeroize::Zeroizing;

    use super::TtyPassword;

    /// No-op on Windows: `readpass::from_tty` restores `SetConsoleMode` via
    /// its own `Drop` guard.
    pub fn restore_terminal_echo() {}

    /// Reads one line from the Windows console with echo disabled.
    pub(crate) fn read_password_from_tty() -> io::Result<TtyPassword> {
        let s = readpass::from_tty()?;
        let bytes = Zeroizing::new(s.as_bytes().to_vec());
        Ok(TtyPassword {
            bytes,
            printed_newline: true,
        })
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use std::io;

    use super::TtyPassword;

    /// No-op on unsupported platforms.
    pub fn restore_terminal_echo() {}

    pub(crate) fn read_password_from_tty() -> io::Result<TtyPassword> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "interactive terminal password reading is not supported on this platform",
        ))
    }
}

pub(crate) use imp::read_password_from_tty;
pub use imp::restore_terminal_echo;
