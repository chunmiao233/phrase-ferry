use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::cli::ReceiveOptions;
use crate::crypto::{
    self, MSG_ACCEPT, MSG_DATA, MSG_END, MSG_FINISH, MSG_OFFER, MSG_START, MSG_VERIFIED, MSG_WANT, Role, be_u32,
    be_u64, digest_from_slice, ensure, finalize_sha256, integrity_abort, internal_error, parse_offer, parse_start,
    protocol_error,
};
use crate::error::{AppError, ErrorCode};
use crate::fsutil::{ExpectedNode, OutputDirectory, TreeKind};
use crate::limits::{CHUNK_BYTES, DATA_FIXED_BODY_BYTES, HASH_BYTES};
use crate::manifest::{EntryKind, Manifest, ManifestEntry, Sha256Digest};
use crate::output::{Completion, Output, ProgressTracker, ReceiveSummary, SummaryMode};
use crate::phrase::{Phrase, RouteMode};
use crate::staging::{ResumeTreeView as ResumeView, StagedBatch, StagedFile};
use crate::terminal;
use crate::transport::{self, Connection};

const BUSY_INTERVAL: Duration = Duration::from_secs(20);
const CHUNK_U64: u64 = CHUNK_BYTES as u64;

type Res<T> = Result<T, AppError>;

pub(crate) fn run(options: ReceiveOptions) -> Result<(), AppError> {
    terminal::preflight_receive(options.phrase_stdin, options.yes)?;
    let line = if options.phrase_stdin {
        terminal::read_phrase_from_stdin()?
    } else {
        terminal::read_phrase_from_tty()?
    };
    let phrase = Phrase::parse(&line)?;
    drop(line);
    let out_dir = OutputDirectory::resolve(&options.output)?;
    let mut stream = transport::connect_receiver(phrase.endpoint(), phrase.room())?;
    let prefix = phrase.handshake_prefix();
    let channel = crypto::handshake(Role::Receiver, phrase.pake_password(), prefix.as_bytes(), &mut stream)?;
    let mode = phrase.mode();
    drop(phrase);
    let mut conn = Connection::new(channel, stream);
    let mut committed = false;
    let result = business(&mut conn, mode, out_dir, &options, &mut committed);
    if let Err(error) = &result
        && !committed
        && let Some(code) = error.abort_byte()
    {
        conn.abort_best_effort(code);
    }
    result
}

fn business(
    conn: &mut Connection,
    mode: RouteMode,
    out_dir: OutputDirectory,
    options: &ReceiveOptions,
    committed: &mut bool,
) -> Res<()> {
    let out = Output::new(options.quiet);
    let offer = conn.recv(false)?;
    ensure(offer[0] == MSG_OFFER, "Expected OFFER message")?;
    let (declared_len, expected) = parse_offer(&offer[1..])?;
    let manifest_bytes = conn.receive_manifest(declared_len, &expected)?;
    let manifest = Manifest::from_json_with_digest(&manifest_bytes, &expected)?;
    let stats = manifest.stats();
    let root_name = manifest.root_name().to_owned();
    let destination = out_dir.ensure_final_absent(&root_name)?;
    let nodes = expected_nodes(&manifest);
    let mut held = None;
    if options.resume {
        let batch = StagedBatch::open_resume(&out_dir, &manifest_bytes)?;
        let view = batch.verify_resume_tree(&nodes)?;
        held = Some((batch, view));
    } else {
        out_dir.ensure_stage_available(&manifest_bytes)?;
    }
    out.receive_summary(&ReceiveSummary {
        mode: match mode {
            RouteMode::Direct => SummaryMode::Direct,
            RouteMode::Relay => SummaryMode::Relay,
        },
        root_name: &root_name,
        files: stats.files,
        dirs: stats.dirs,
        total_bytes: stats.total_bytes,
        final_path: &destination,
        resumed: options.resume,
    });
    if !options.yes && !terminal::confirm_receive()? {
        drop(held.take());
        conn.decline_best_effort();
        return Err(AppError::from_code(ErrorCode::Declined));
    }
    let (batch, view) = match held.take() {
        Some(pair) => pair,
        None => (
            StagedBatch::create_new(&out_dir, manifest_bytes)?,
            ResumeView::default(),
        ),
    };
    for entry in manifest.entries() {
        if entry.kind == EntryKind::Dir {
            batch.ensure_payload_directory(&entry.path)?;
        }
    }
    conn.send(MSG_ACCEPT, expected.as_bytes())?;
    let mut transfer = Transfer {
        conn,
        batch: &batch,
        buffer: vec![0u8; CHUNK_BYTES],
        progress: ProgressTracker::new(&out, stats.files, stats.total_bytes),
    };
    transfer.progress.start();
    let mut file_no = 0usize;
    for (manifest_index, entry) in manifest.entries().iter().enumerate() {
        if entry.kind != EntryKind::File {
            continue;
        }
        file_no += 1;
        let index = u32::try_from(manifest_index).map_err(|_| internal_error())?;
        let staged_size = view.staged_file_size(&entry.path);
        transfer.file(entry, index, file_no, staged_size)?;
    }
    let done = transfer.progress.done()?;
    if done != stats.total_bytes {
        return Err(internal_error());
    }
    transfer.progress.finish();
    let resumed = transfer.progress.resumed;
    let transferred = transfer.progress.transferred;
    drop(transfer);
    let finish = conn.recv(false)?;
    ensure(finish.len() == 1 + HASH_BYTES, "Invalid FINISH message")?;
    ensure(finish[0] == MSG_FINISH, "Invalid FINISH message")?;
    if finish[1..] != expected.as_bytes()[..] {
        return Err(integrity_abort("FINISH digest does not match manifest"));
    }
    let finished = || batch.verify_finished_tree(&nodes);
    conn.run_with_busy(BUSY_INTERVAL, finished)?;
    batch.commit(&root_name)?;
    *committed = true;
    if !conn.send_receipt(expected.as_bytes()) {
        return Err(AppError::new(
            ErrorCode::Unconfirmed,
            "Transfer committed locally, but the receipt could not be sent; the sender may report E_UNCONFIRMED",
        ));
    }
    out.complete(&Completion {
        files: stats.files,
        dirs: stats.dirs,
        total_bytes: stats.total_bytes,
        resumed_bytes: resumed,
        transferred_bytes: transferred,
        manifest_sha256: expected.as_bytes(),
    });
    Ok(())
}

struct Transfer<'a> {
    conn: &'a mut Connection,
    batch: &'a StagedBatch,
    buffer: Vec<u8>,
    progress: ProgressTracker<'a>,
}

impl Transfer<'_> {
    fn file(&mut self, entry: &ManifestEntry, index: u32, file_no: usize, staged_size: Option<u64>) -> Res<()> {
        self.progress.current = file_no;
        let expected = entry.sha256.ok_or_else(internal_error)?;
        if matches!(staged_size, Some(size) if size > entry.size) {
            return Err(resume_error("Staged file is larger than manifest"));
        }
        let mut staged = self.batch.open_or_create_file(&entry.path, entry.size)?;
        let initial_len = staged.len();
        match staged_size {
            Some(size) if size == initial_len => {}
            Some(_) => return Err(resume_error("Staged file changed while resuming")),
            None if staged.was_existing() => {
                return Err(resume_error("Unexpected staged file exists"));
            }
            None => {}
        }
        let offset = if initial_len == entry.size {
            initial_len
        } else {
            (initial_len / CHUNK_U64) * CHUNK_U64
        };
        let mut hasher = Sha256::new();
        let mut pulse = Instant::now();
        if offset > 0 {
            self.read_hash(&mut staged, offset, &mut hasher, &mut pulse, true)?;
        }
        let prefix_digest = finalize_sha256(hasher.clone());
        let mut want_body = [0u8; 4 + 8 + HASH_BYTES];
        want_body[..4].copy_from_slice(&index.to_be_bytes());
        want_body[4..12].copy_from_slice(&offset.to_be_bytes());
        want_body[12..].copy_from_slice(prefix_digest.as_bytes());
        self.conn.send(MSG_WANT, &want_body)?;
        let start = self.conn.recv(true)?;
        ensure(start[0] == MSG_START, "Expected START message")?;
        let (start_index, start_offset) = parse_start(&start[1..])?;
        let matched = start_index == index && start_offset == offset;
        ensure(matched, "START mismatch")?;
        if staged.len() > offset {
            staged.truncate_to_prefix(offset)?;
        } else if staged.len() < offset {
            return Err(resume_path_error("Staged prefix is short", staged.path()));
        }
        self.progress.add_resumed(offset)?;
        let mut position = offset;
        let end_digest = loop {
            let frame = self.conn.recv(false)?;
            let (kind, body) = (frame[0], &frame[1..]);
            match kind {
                MSG_DATA => {
                    let body_len = body.len();
                    let valid_len =
                        (DATA_FIXED_BODY_BYTES + 1..=DATA_FIXED_BODY_BYTES + CHUNK_BYTES).contains(&body_len);
                    ensure(valid_len, "Invalid DATA length")?;
                    let (header, data) = body.split_at(DATA_FIXED_BODY_BYTES);
                    let ordered = be_u32(&header[..4])? == index && be_u64(&header[4..])? == position;
                    ensure(ordered, "Bad DATA order")?;
                    let Some(remaining) = entry.size.checked_sub(position) else {
                        return Err(protocol_error("DATA offset out of range"));
                    };
                    let data_len = u64::try_from(data.len()).map_err(|_| internal_error())?;
                    ensure(data_len <= remaining, "DATA exceeds file")?;
                    let valid_chunk = data_len == remaining || data.len() == CHUNK_BYTES;
                    ensure(valid_chunk, "Bad DATA chunk")?;
                    staged.write_at(position, data)?;
                    hasher.update(data);
                    position = position.checked_add(data_len).ok_or_else(internal_error)?;
                    self.progress.add_transferred(data_len)?;
                    self.progress.maybe();
                }
                MSG_END => {
                    ensure(body.len() == 4 + HASH_BYTES, "Bad END length")?;
                    ensure(be_u32(&body[..4])? == index, "Bad END index")?;
                    ensure(position == entry.size, "Early END")?;
                    break digest_from_slice(&body[4..])?;
                }
                _ => return Err(protocol_error("Expected DATA or END")),
            }
        };
        if entry.size >= CHUNK_U64 {
            self.conn.busy()?;
        }
        staged
            .file_mut()
            .flush()
            .map_err(|_| io_path_error("Cannot flush file", staged.path()))?;
        staged.sync_all()?;
        let running_digest = finalize_sha256(hasher);
        let mut verify_pulse = Instant::now();
        let disk_digest = self.verify_staged(&mut staged, entry.size, &mut verify_pulse)?;
        if running_digest != expected || end_digest != expected || disk_digest != expected {
            return Err(integrity_abort("File digest mismatch"));
        }
        let mut verified_body = [0u8; 4 + HASH_BYTES];
        verified_body[..4].copy_from_slice(&index.to_be_bytes());
        verified_body[4..].copy_from_slice(expected.as_bytes());
        self.conn.send(MSG_VERIFIED, &verified_body)?;
        drop(staged);
        self.progress.maybe();
        Ok(())
    }

    fn read_hash(
        &mut self,
        file: &mut StagedFile,
        len: u64,
        hasher: &mut Sha256,
        pulse: &mut Instant,
        prefix: bool,
    ) -> Res<()> {
        file.file_mut()
            .seek(SeekFrom::Start(0))
            .map_err(|_| io_path_error("Cannot seek staged file", file.path()))?;
        let read_message = if prefix {
            "Cannot read prefix"
        } else {
            "Cannot reread staged"
        };
        let mut remaining = len;
        while remaining > 0 {
            let want = remaining.min(CHUNK_U64) as usize;
            let count = loop {
                match file.file_mut().read(&mut self.buffer[..want]) {
                    Ok(n) => break n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(_) => return Err(io_path_error(read_message, file.path())),
                }
            };
            if count == 0 && prefix {
                return Err(resume_path_error("Staged prefix is short", file.path()));
            }
            if count == 0 {
                return Err(integrity_abort("Staged file is shorter than declared"));
            }
            hasher.update(&self.buffer[..count]);
            remaining -= count as u64;
            if pulse.elapsed() >= BUSY_INTERVAL {
                self.conn.busy()?;
                *pulse = Instant::now();
            }
            self.progress.maybe();
        }
        Ok(())
    }

    fn verify_staged(&mut self, file: &mut StagedFile, expected_len: u64, pulse: &mut Instant) -> Res<Sha256Digest> {
        let mut hasher = Sha256::new();
        self.read_hash(file, expected_len, &mut hasher, pulse, false)?;
        let actual_len = file
            .file_mut()
            .seek(SeekFrom::End(0))
            .map_err(|_| io_path_error("Cannot check staged length", file.path()))?;
        if actual_len != expected_len {
            return Err(integrity_abort("Staged file length mismatch"));
        }
        Ok(finalize_sha256(hasher))
    }
}

fn expected_nodes(manifest: &Manifest) -> Vec<ExpectedNode> {
    let mut nodes = Vec::with_capacity(manifest.entries().len());
    for entry in manifest.entries() {
        let dir = entry.kind == EntryKind::Dir;
        nodes.push(ExpectedNode {
            path: entry.path.clone(),
            kind: if dir { TreeKind::Directory } else { TreeKind::File },
            size: if dir { 0 } else { entry.size },
        });
    }
    nodes
}

fn resume_error(message: &str) -> AppError {
    AppError::new(ErrorCode::Resume, message)
}

fn resume_path_error(message: &str, path: &Path) -> AppError {
    AppError::with_path(ErrorCode::Resume, message, path)
}

fn io_path_error(prefix: &str, path: &Path) -> AppError {
    AppError::with_path(ErrorCode::Io, prefix, path)
}
