use crate::cli::{SendOptions, SendRoute};
use crate::crypto::{self, Role, SecureChannel};
use crate::error::ErrorCode::{Declined, Integrity, Internal, Io, Protocol, Unconfirmed};
use crate::error::{AbortCode, AppError, EXIT_NETWORK, quote_text};
use crate::limits::{
    CHUNK_BYTES, HASH_BYTES, MANUAL_CONFIRM_TIMEOUT, PAIRING_WAIT_TIMEOUT, PEER_CONFIRMATION_GRACE, PROGRESS_INTERVAL,
};
use crate::manifest::{EntryKind, Sha256Digest};
use crate::output::{Completion, Output, ProgressSnapshot};
use crate::phrase::{Phrase, RouteMode, generate_phrase};
use crate::source::ScannedSource;
use crate::terminal;
use crate::transport::{
    Deadline, accept_direct_sender, bind_direct_listener, register_relay_sender, wait_for_relay_pairing,
};
use std::io::{self, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
type Res<T> = Result<T, AppError>;
type Totals = (u64, u64);
struct TransferContext<'a>(bool, bool, &'static str, &'a ScannedSource, u32);
struct Link<'a>(&'a mut SecureChannel, &'a mut TcpStream);
impl Link<'_> {
    fn send(&mut self, kind: u8, body: &[u8]) -> Res<()> {
        self.0.send_frame(self.1, kind, body)
    }
    fn recv(&mut self) -> Res<Vec<u8>> {
        self.0.recv_frame(self.1)
    }
}
struct Progress(AtomicUsize, [AtomicU64; 2], (usize, u64, Instant));
struct Meter(Arc<Progress>, Option<JoinHandle<()>>);
pub(crate) fn run(options: SendOptions) -> Res<()> {
    terminal::preflight_send(options.yes)?;
    let output = Output::new(options.quiet);
    let scanned = ScannedSource::scan(&options.path, &output)?;
    let manifest_len = scanned.manifest_bytes().len() as u32;
    let (p, mut s, mode) = match options.route {
        SendRoute::Direct { listen } => {
            let listener = bind_direct_listener(listen)?;
            let p = generate_phrase(RouteMode::Direct, listener.local_addr())?;
            publish_phrase(&p, &output)?;
            let wait = Deadline::after(PAIRING_WAIT_TIMEOUT);
            let s = accept_direct_sender(listener, p.room(), wait)?;
            (p, s, "direct")
        }
        SendRoute::Relay { endpoint } => {
            let p = generate_phrase(RouteMode::Relay, endpoint)?;
            let mut s = register_relay_sender(endpoint, p.room())?;
            let wait = Deadline::after(PAIRING_WAIT_TIMEOUT);
            publish_phrase(&p, &output)?;
            wait_for_relay_pairing(&mut s, wait)?;
            (p, s, "relay")
        }
    };
    let pfx = p.handshake_prefix();
    let mut c = crypto::handshake(Role::Sender, p.pake_password(), pfx.as_bytes(), &mut s)?;
    drop(pfx);
    drop(p);
    let ctx = TransferContext(options.yes, options.quiet, mode, &scanned, manifest_len);
    match execute(&ctx, &mut c, &mut s) {
        Ok((resumed, transferred)) => {
            let stats = scanned.manifest().stats();
            output.complete(&Completion {
                files: stats.files,
                dirs: stats.dirs,
                total_bytes: stats.total_bytes,
                resumed_bytes: resumed,
                transferred_bytes: transferred,
                manifest_sha256: scanned.manifest_digest().as_bytes(),
            });
            Ok(())
        }
        Err(error) => {
            if let Some(code) = error.abort_byte() {
                let _ = c.send_frame_wait(&mut s, 0x03, &[code], Duration::from_secs(1));
            }
            Err(error)
        }
    }
}
fn publish_phrase(phrase: &Phrase, output: &Output) -> Res<()> {
    let rendered = phrase.render();
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{}", rendered.as_str()).map_err(|_| AppError::from_code(Io))?;
    stdout.flush().map_err(|_| AppError::from_code(Io))?;
    drop(rendered);
    output.share_hint();
    Ok(())
}
fn execute(ctx: &TransferContext<'_>, c: &mut SecureChannel, s: &mut TcpStream) -> Res<Totals> {
    let src = ctx.3;
    let manifest = src.manifest_bytes();
    let mdig = src.manifest_digest().as_bytes();
    let stats = src.manifest().stats();
    let mode = ctx.2;
    let root = quote_text(src.root_name());
    let (files, dirs, bytes) = (stats.files, stats.dirs, stats.total_bytes);
    let _ = writeln!(
        io::stderr(),
        "Mode: {mode}\nRoot: {root}\nFiles: {files}\nDirectories: {dirs}\nBytes: {bytes}"
    );
    let mut link = Link(c, s);
    if !ctx.0 && !terminal::confirm_send()? {
        let _ = link.send(0x02, &[]);
        return Err(AppError::from_code(Declined));
    }
    link.send(0x10, &[&ctx.4.to_be_bytes()[..], mdig].concat())?;
    for chunk in manifest.chunks(CHUNK_BYTES) {
        link.send(0x11, chunk)?;
    }
    let wait = MANUAL_CONFIRM_TIMEOUT + PEER_CONFIRMATION_GRACE;
    let frame = recv_ready(&mut link, Some(wait))?;
    let (&kind, body) = frame.split_first().ok_or_else(protocol)?;
    match kind {
        0x02 if body.is_empty() => return Err(AppError::from_code(Declined)),
        0x02 => return Err(protocol()),
        0x12 if body == &mdig[..] => {}
        0x12 if body.len() == HASH_BYTES => return Err(content_integrity()),
        _ => return Err(protocol()),
    }
    let p = Arc::new(Progress(
        AtomicUsize::new(stats.files.min(1)),
        [AtomicU64::new(0), AtomicU64::new(0)],
        (stats.files, stats.total_bytes, Instant::now()),
    ));
    let mut handle = None;
    if !ctx.1 {
        let worker = Arc::clone(&p);
        let h = thread::Builder::new()
            .spawn(move || progress_loop(worker))
            .map_err(|_| AppError::from_code(Internal))?;
        handle = Some(h);
    }
    let meter = Meter(p, handle);
    emit_progress(&meter.0);
    let (mut resumed, mut transferred) = (0u64, 0u64);
    let mut data_body = Vec::new();
    let mut file_position = 0usize;
    for (manifest_index, entry) in src.manifest().entries().iter().enumerate() {
        if entry.kind != EntryKind::File {
            continue;
        }
        file_position += 1;
        meter.0.0.store(file_position, Ordering::Relaxed);
        let idx = manifest_index as u32;
        let frame = recv_indexed(&mut link, 0x20, idx, 8 + HASH_BYTES)?;
        let off = u64::from_be_bytes(frame[5..13].try_into().map_err(|_| protocol())?);
        let prefix: [u8; HASH_BYTES] = frame[13..].try_into().map_err(|_| protocol())?;
        let exp = Sha256Digest::from_bytes(prefix);
        let mut t = src.begin_file_transfer(manifest_index, off, &exp, || link.send(0x04, &[]))?;
        let pos0 = t.position();
        link.send(0x21, &[&idx.to_be_bytes()[..], &pos0.to_be_bytes()[..]].concat())?;
        resumed += pos0;
        meter.0.1[0].fetch_add(pos0, Ordering::Relaxed);
        loop {
            let pos = t.position();
            let Some(chunk) = t.read_next_chunk()? else {
                break;
            };
            data_body.clear();
            data_body.extend_from_slice(&idx.to_be_bytes());
            data_body.extend_from_slice(&pos.to_be_bytes());
            data_body.extend_from_slice(chunk);
            link.send(0x22, &data_body)?;
            let len = chunk.len() as u64;
            transferred += len;
            meter.0.1[1].fetch_add(len, Ordering::Relaxed);
        }
        let d = t.verify_end()?;
        link.send(0x23, &[&idx.to_be_bytes()[..], d.as_bytes()].concat())?;
        let frame = recv_indexed(&mut link, 0x24, idx, HASH_BYTES)?;
        ensure(&frame[5..] == d.as_bytes(), content_integrity())?;
    }
    emit_progress(&meter.0);
    drop(meter);
    link.send(0x30, mdig)?;
    loop {
        let frame = link.recv().map_err(receipt_error)?;
        let (&kind, body) = frame.split_first().ok_or_else(protocol)?;
        if control(kind, body)? {
            continue;
        }
        ensure(kind == 0x31 && body.len() == HASH_BYTES, protocol())?;
        ensure(body == &mdig[..], content_integrity())?;
        return Ok((resumed, transferred));
    }
}
fn recv_ready(link: &mut Link<'_>, wait: Option<Duration>) -> Res<Vec<u8>> {
    loop {
        let frame = match wait {
            Some(timeout) => link.0.recv_frame_wait(link.1, timeout)?,
            None => link.recv()?,
        };
        let (&kind, body) = frame.split_first().ok_or_else(protocol)?;
        if !control(kind, body)? {
            return Ok(frame);
        }
    }
}
fn recv_indexed(link: &mut Link<'_>, kind: u8, index: u32, tail: usize) -> Res<Vec<u8>> {
    let frame = recv_ready(link, None)?;
    let (&got, body) = frame.split_first().ok_or_else(protocol)?;
    let ok = got == kind && body.len() == 4 + tail && body.starts_with(&index.to_be_bytes());
    ensure(ok, protocol())?;
    Ok(frame)
}
fn control(kind: u8, body: &[u8]) -> Res<bool> {
    match (kind, body) {
        (0x04, []) => Ok(true),
        (0x03, [code]) => Err(AppError::from_peer_abort(*code).unwrap_or_else(protocol)),
        (0x04, _) | (0x03, _) => Err(protocol()),
        _ => Ok(false),
    }
}
fn receipt_error(error: AppError) -> AppError {
    match error.exit_code() == EXIT_NETWORK {
        true => AppError::new(Unconfirmed, "FINISH unconfirmed; verify the destination"),
        false => error,
    }
}
fn ensure(ok: bool, error: AppError) -> Res<()> {
    ok.then_some(()).ok_or(error)
}
fn protocol() -> AppError {
    AppError::from_code(Protocol)
}
fn content_integrity() -> AppError {
    AppError::from_code(Integrity).with_abort(AbortCode::Protocol)
}
impl Drop for Meter {
    fn drop(&mut self) {
        self.0.0.store(usize::MAX, Ordering::Release);
        let _ = self.1.take().map(JoinHandle::join);
    }
}
fn progress_loop(p: Arc<Progress>) {
    let mut last = Instant::now();
    while p.0.load(Ordering::Acquire) != usize::MAX {
        thread::sleep(Duration::from_millis(100));
        if p.0.load(Ordering::Acquire) != usize::MAX && last.elapsed() >= PROGRESS_INTERVAL {
            emit_progress(&p);
            last = Instant::now();
        }
    }
}
fn emit_progress(p: &Progress) {
    let sent = p.1[1].load(Ordering::Relaxed);
    let elapsed = p.2.2.elapsed().as_nanos();
    let rate = u128::from(sent)
        .saturating_mul(1_000_000_000)
        .checked_div(elapsed)
        .map_or(0, |v| u64::try_from(v).unwrap_or(u64::MAX));
    Output::new(false).progress(&ProgressSnapshot {
        file_index: p.0.load(Ordering::Relaxed),
        file_count: p.2.0,
        done_bytes: p.1[0].load(Ordering::Relaxed) + sent,
        total_bytes: p.2.1,
        bytes_per_second: rate,
    });
}
