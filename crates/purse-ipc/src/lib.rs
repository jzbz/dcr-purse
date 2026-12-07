// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Parent-process pipe IPC runtime (`--pipetx` / `--piperx`, spec 21 §4.2 &
//! §5.6, OQ1 (a), OQ8 (a)).
//!
//! Adopts inherited descriptors without `unsafe` code (matching
//! `dcroxide-node/src/pipeserve.rs`): Linux `pidfd_getfd` with `/proc/self/fd`
//! and `/dev/fd` fallback on Unix, and `dcroxide_winsvc::adopt_inherited_handle`
//! on Windows.

pub mod frame;

use std::fs::File;
use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::thread;

use purse_logging::SubsystemLogger;

pub use crate::frame::{
    PROTOCOL_VERSION, PipeMessage, TYPE_GRPC_LISTENER, TYPE_ISSUED_CLIENT_CERT,
    TYPE_JSONRPC_LISTENER,
};

enum Outgoing {
    Message(PipeMessage),
    Flush(mpsc::Sender<()>),
}

/// Child-to-parent `--pipetx` notifier handle.
///
/// Senders never deadlock even when `--pipetx` is unset or the pipe breaks: a
/// background drain thread keeps receiving and discarding messages (mirroring
/// `drainOutgoingPipeMessages` in `dcrwallet/ipc.go`).
#[derive(Clone)]
pub struct PipeTx {
    tx: mpsc::SyncSender<Outgoing>,
    rpc_listener_events: bool,
    issue_client_cert: bool,
}

impl PipeTx {
    /// Starts the `--pipetx` writer thread (or drain thread when `pipe_tx` is
    /// `None` or fails to adopt).
    #[must_use]
    pub fn start(
        pipe_tx: Option<u64>,
        rpc_listener_events: bool,
        issue_client_cert: bool,
        log: SubsystemLogger,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Outgoing>(0);
        match pipe_tx {
            Some(fd) => match open_inherited_fd(fd, true) {
                Ok(pipe) => {
                    let _ = thread::Builder::new()
                        .name("pipetx".to_string())
                        .spawn(move || run_tx_file(pipe, fd, rx, &log));
                }
                Err(err) => {
                    log.error(&format!(
                        "Failed to write to pipe: {}",
                        format_pipe_error("write", fd, &err)
                    ));
                    spawn_drain(rx);
                }
            },
            None => spawn_drain(rx),
        }
        Self {
            tx,
            rpc_listener_events,
            issue_client_cert,
        }
    }

    /// Starts a `PipeTx` writing to an arbitrary [`Write`] sink (for
    /// deterministic unit tests).
    #[must_use]
    pub fn from_writer(
        mut writer: Box<dyn Write + Send>,
        rpc_listener_events: bool,
        issue_client_cert: bool,
        log: SubsystemLogger,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Outgoing>(0);
        let _ = thread::Builder::new()
            .name("pipetx-test".to_string())
            .spawn(move || {
                while let Ok(item) = rx.recv() {
                    match item {
                        Outgoing::Message(msg) => {
                            let bytes = msg.encode();
                            if let Err(e) = writer.write_all(&bytes).and_then(|()| writer.flush()) {
                                log.error(&format!("Failed to write to pipe: {e}"));
                                break;
                            }
                        }
                        Outgoing::Flush(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
                drain_loop(rx);
            });
        Self {
            tx,
            rpc_listener_events,
            issue_client_cert,
        }
    }

    /// Emits a `jsonrpclistener` event if `--rpclistenerevents` is enabled.
    pub fn notify_jsonrpc_listener(&self, addr: &str) {
        if self.rpc_listener_events {
            let _ = self.tx.send(Outgoing::Message(PipeMessage::JsonRpcListener(
                addr.to_string(),
            )));
        }
    }

    /// Emits a `grpclistener` event if `--rpclistenerevents` is enabled.
    pub fn notify_grpc_listener(&self, addr: &str) {
        if self.rpc_listener_events {
            let _ = self.tx.send(Outgoing::Message(PipeMessage::GrpcListener(
                addr.to_string(),
            )));
        }
    }

    /// Emits an `issuedclientcertificate` event (`key_pem || cert_pem || ca_pem`)
    /// if `--issueclientcert` is enabled.
    pub fn notify_issued_client_cert(&self, key_pem: &[u8], cert_pem: &[u8], ca_pem: &[u8]) {
        if self.issue_client_cert {
            let mut payload = Vec::with_capacity(
                key_pem
                    .len()
                    .saturating_add(cert_pem.len())
                    .saturating_add(ca_pem.len()),
            );
            payload.extend_from_slice(key_pem);
            payload.extend_from_slice(cert_pem);
            payload.extend_from_slice(ca_pem);
            let _ = self
                .tx
                .send(Outgoing::Message(PipeMessage::IssuedClientCertificate(
                    payload,
                )));
        }
    }

    /// Blocks until every previously queued message has been written (or
    /// drained).
    pub fn wait_flushed(&self) {
        let (ack_tx, ack_rx) = mpsc::channel();
        if self.tx.send(Outgoing::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }
}

/// Starts the parent-to-child `--piperx` reader thread (`serviceControlPipeRx`,
/// spec 21 §5.6).
///
/// Discards all bytes until EOF or read error (logging non-EOF errors under
/// `DCRW`), then invokes `on_shutdown`.
pub fn start_pipe_rx(pipe_rx: u64, log: SubsystemLogger, on_shutdown: Box<dyn FnOnce() + Send>) {
    let _ = thread::Builder::new()
        .name("piperx".to_string())
        .spawn(move || {
            let mut pipe = match open_inherited_fd(pipe_rx, false) {
                Ok(f) => f,
                Err(err) => {
                    log.error(&format!(
                        "Failed to read from pipe: {}",
                        format_pipe_error("read", pipe_rx, &err)
                    ));
                    on_shutdown();
                    return;
                }
            };
            let mut scratch = [0u8; 1024];
            loop {
                match pipe.read(&mut scratch) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if let Err(err) = wait_ready(&pipe, false) {
                            log.error(&format!(
                                "Failed to read from pipe: {}",
                                format_pipe_error("read", pipe_rx, &err)
                            ));
                            break;
                        }
                    }
                    Err(err) => {
                        log.error(&format!(
                            "Failed to read from pipe: {}",
                            format_pipe_error("read", pipe_rx, &err)
                        ));
                        break;
                    }
                }
            }
            on_shutdown();
        });
}

/// Starts a `--piperx` reader over an injected [`Read`] source (for unit tests).
pub fn start_pipe_rx_reader(
    mut reader: Box<dyn Read + Send>,
    log: SubsystemLogger,
    on_shutdown: Box<dyn FnOnce() + Send>,
) {
    let _ = thread::Builder::new()
        .name("piperx-test".to_string())
        .spawn(move || {
            let mut scratch = [0u8; 1024];
            loop {
                match reader.read(&mut scratch) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        log.error(&format!("Failed to read from pipe: {err}"));
                        break;
                    }
                }
            }
            on_shutdown();
        });
}

fn spawn_drain(rx: mpsc::Receiver<Outgoing>) {
    let _ = thread::Builder::new()
        .name("pipetx-drain".to_string())
        .spawn(move || drain_loop(rx));
}

fn drain_loop(rx: mpsc::Receiver<Outgoing>) {
    while let Ok(item) = rx.recv() {
        if let Outgoing::Flush(ack) = item {
            let _ = ack.send(());
        }
    }
}

fn run_tx_file(pipe: File, fd: u64, rx: mpsc::Receiver<Outgoing>, log: &SubsystemLogger) {
    while let Ok(item) = rx.recv() {
        match item {
            Outgoing::Message(msg) => {
                if let Err(err) = write_all_waiting(&pipe, &msg.encode()) {
                    log.error(&format!(
                        "Failed to write to pipe: {}",
                        format_pipe_error("write", fd, &err)
                    ));
                    break;
                }
            }
            Outgoing::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }
    drain_loop(rx);
}

fn write_all_waiting(mut pipe: &File, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match pipe.write(bytes) {
            Ok(0) => {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "unexpected EOF"));
            }
            Ok(n) => bytes = bytes.get(n..).unwrap_or_default(),
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => wait_ready(pipe, true)?,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn wait_ready(pipe: &File, write: bool) -> io::Result<()> {
    use rustix::event::{PollFd, PollFlags, poll};
    let flags = if write { PollFlags::OUT } else { PollFlags::IN };
    let mut fds = [PollFd::new(pipe, flags)];
    match poll(&mut fds, None) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(unix))]
fn wait_ready(_pipe: &File, _write: bool) -> io::Result<()> {
    Ok(())
}

fn format_pipe_error(op: &str, fd: u64, err: &io::Error) -> String {
    if err.kind() == io::ErrorKind::InvalidInput && err.raw_os_error().is_none() {
        return err.to_string();
    }
    format!("{op} |{fd}: {err}")
}

#[cfg(unix)]
fn open_inherited_fd(fd: u64, write: bool) -> io::Result<File> {
    if i64::try_from(fd).is_err() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid argument",
        ));
    }

    #[cfg(target_os = "linux")]
    match duplicate_own_fd(fd) {
        Ok(file) => return Ok(file),
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::BADF.raw_os_error()) => {
            return Err(e);
        }
        Err(_) => {}
    }

    let proc_path = format!("/proc/self/fd/{fd}");
    let dev_path = format!("/dev/fd/{fd}");
    let path = if std::path::Path::new(&proc_path).exists() {
        proc_path
    } else {
        dev_path
    };
    std::fs::OpenOptions::new()
        .read(!write)
        .write(write)
        .open(path)
}

#[cfg(target_os = "linux")]
fn duplicate_own_fd(fd: u64) -> io::Result<File> {
    use rustix::process::{PidfdFlags, PidfdGetfdFlags, getpid, pidfd_getfd, pidfd_open};
    let target = i32::try_from(fd).map_err(|_| io::Error::from(rustix::io::Errno::BADF))?;
    let pidfd = pidfd_open(getpid(), PidfdFlags::empty())?;
    Ok(File::from(pidfd_getfd(
        &pidfd,
        target,
        PidfdGetfdFlags::empty(),
    )?))
}

#[cfg(windows)]
fn open_inherited_fd(fd: u64, _write: bool) -> io::Result<File> {
    dcroxide_winsvc::adopt_inherited_handle(fd)
}

#[cfg(not(any(unix, windows)))]
fn open_inherited_fd(_fd: u64, _write: bool) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "pipe descriptors are not supported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use purse_logging::{LogBackend, LogFlags};
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn pipetx_emits_client_cert_before_listeners_and_respects_gates() {
        let log_backend = LogBackend::with_writer(Box::new(io::sink()), LogFlags::default(), 0);
        let log = log_backend.logger("DCRW");
        let buf = SharedBuf::default();

        let tx = PipeTx::from_writer(Box::new(buf.clone()), true, true, log);
        tx.notify_issued_client_cert(b"KEY\n", b"CERT\n", b"CA\n");
        tx.notify_grpc_listener("127.0.0.1:9111");
        tx.notify_jsonrpc_listener("127.0.0.1:9110");
        tx.wait_flushed();

        let bytes = buf.0.lock().unwrap().clone();
        let mut cur = Cursor::new(bytes);
        assert_eq!(
            PipeMessage::decode(&mut cur).unwrap(),
            Some(PipeMessage::IssuedClientCertificate(
                b"KEY\nCERT\nCA\n".to_vec()
            ))
        );
        assert_eq!(
            PipeMessage::decode(&mut cur).unwrap(),
            Some(PipeMessage::GrpcListener("127.0.0.1:9111".to_string()))
        );
        assert_eq!(
            PipeMessage::decode(&mut cur).unwrap(),
            Some(PipeMessage::JsonRpcListener("127.0.0.1:9110".to_string()))
        );
        assert_eq!(PipeMessage::decode(&mut cur).unwrap(), None);
    }

    #[test]
    fn piperx_triggers_shutdown_on_eof() {
        let log_backend = LogBackend::with_writer(Box::new(io::sink()), LogFlags::default(), 0);
        let log = log_backend.logger("DCRW");
        let (done_tx, done_rx) = mpsc::channel();
        start_pipe_rx_reader(
            Box::new(Cursor::new(b"ignored bytes".to_vec())),
            log,
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        );
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("shutdown triggered on EOF");
    }

    #[cfg(unix)]
    #[test]
    fn real_os_pipe_roundtrip_tx_and_rx() {
        use std::os::fd::AsRawFd;

        let log_backend = LogBackend::with_writer(Box::new(io::sink()), LogFlags::default(), 0);
        let log = log_backend.logger("DCRW");

        // 1. Real OS pipe for --pipetx (adopted via pidfd_getfd / /dev/fd).
        let (mut tx_reader, tx_writer) = std::io::pipe().expect("os pipe");
        let tx_fd = u64::try_from(tx_writer.as_raw_fd()).expect("non-negative fd");
        let pipe_tx = PipeTx::start(Some(tx_fd), true, true, log.clone());
        pipe_tx.notify_jsonrpc_listener("127.0.0.1:19557");
        pipe_tx.wait_flushed();
        drop(pipe_tx);
        drop(tx_writer);

        assert_eq!(
            PipeMessage::decode(&mut tx_reader).unwrap(),
            Some(PipeMessage::JsonRpcListener("127.0.0.1:19557".to_string()))
        );

        // 2. Real OS pipe for --piperx (closing parent write end triggers shutdown).
        let (rx_reader, rx_writer) = std::io::pipe().expect("os pipe");
        let rx_fd = u64::try_from(rx_reader.as_raw_fd()).expect("non-negative fd");
        let (done_tx, done_rx) = mpsc::channel();
        start_pipe_rx(
            rx_fd,
            log,
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        );
        drop(rx_writer);
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("shutdown triggered when parent closed --piperx");
        drop(rx_reader);
    }
}
