use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::error::{AppError, ErrorCode, quote_path, quote_text};
use crate::limits::{HASH_BYTES, PROGRESS_INTERVAL};
use crate::manifest::Sha256Digest;

#[allow(dead_code)]
const SEND_PROMPT: &str = "Send to the paired receiver? [y/N] ";
const SHARE_HINT: &str = "Share this one-time phrase privately.";

static CLI_QUIET: AtomicBool = AtomicBool::new(false);

pub(crate) fn configure_quiet(quiet: bool) {
    CLI_QUIET.store(quiet, Ordering::Release);
}

fn progress_suppressed(local_quiet: bool) -> bool {
    local_quiet || CLI_QUIET.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SummaryMode {
    Direct,
    Relay,
}

impl SummaryMode {
    const fn label(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Relay => "relay",
        }
    }
}

pub(crate) struct ProgressSnapshot {
    pub(crate) file_index: usize,
    pub(crate) file_count: usize,
    pub(crate) done_bytes: u64,
    pub(crate) total_bytes: u64,
    pub(crate) bytes_per_second: u64,
}

pub(crate) struct ProgressTracker<'a> {
    output: &'a Output,
    start: Instant,
    last: Instant,
    files: usize,
    pub(crate) current: usize,
    total: u64,
    pub(crate) resumed: u64,
    pub(crate) transferred: u64,
}

impl<'a> ProgressTracker<'a> {
    pub(crate) fn new(output: &'a Output, files: usize, total: u64) -> Self {
        let now = Instant::now();
        Self {
            output,
            start: now,
            last: now,
            files,
            current: usize::from(files > 0),
            total,
            resumed: 0,
            transferred: 0,
        }
    }

    pub(crate) fn start(&mut self) {
        self.last = Instant::now();
        self.emit();
    }

    pub(crate) fn maybe(&mut self) {
        if self.last.elapsed() >= PROGRESS_INTERVAL {
            self.emit();
            self.last = Instant::now();
        }
    }

    pub(crate) fn finish(&mut self) {
        self.current = self.files;
        self.emit();
    }

    pub(crate) fn add_resumed(&mut self, bytes: u64) -> Result<(), AppError> {
        self.resumed = self
            .resumed
            .checked_add(bytes)
            .ok_or_else(|| AppError::from_code(ErrorCode::Internal))?;
        Ok(())
    }

    pub(crate) fn add_transferred(&mut self, bytes: u64) -> Result<(), AppError> {
        self.transferred = self
            .transferred
            .checked_add(bytes)
            .ok_or_else(|| AppError::from_code(ErrorCode::Internal))?;
        Ok(())
    }

    pub(crate) fn done(&self) -> Result<u64, AppError> {
        self.resumed
            .checked_add(self.transferred)
            .ok_or_else(|| AppError::from_code(ErrorCode::Internal))
    }

    fn emit(&self) {
        let secs = self.start.elapsed().as_secs();
        let bytes_per_second = self.transferred.checked_div(secs).unwrap_or(0);
        self.output.progress(&ProgressSnapshot {
            file_index: self.current,
            file_count: self.files,
            done_bytes: self.resumed + self.transferred,
            total_bytes: self.total,
            bytes_per_second,
        });
    }
}

#[allow(dead_code)]
pub(crate) struct SendSummary<'a> {
    pub(crate) mode: SummaryMode,
    pub(crate) root_name: &'a str,
    pub(crate) files: usize,
    pub(crate) dirs: usize,
    pub(crate) total_bytes: u64,
}

pub(crate) struct ReceiveSummary<'a> {
    pub(crate) mode: SummaryMode,
    pub(crate) root_name: &'a str,
    pub(crate) files: usize,
    pub(crate) dirs: usize,
    pub(crate) total_bytes: u64,
    pub(crate) final_path: &'a Path,
    pub(crate) resumed: bool,
}

pub(crate) struct Completion<'a> {
    pub(crate) files: usize,
    pub(crate) dirs: usize,
    pub(crate) total_bytes: u64,
    pub(crate) resumed_bytes: u64,
    pub(crate) transferred_bytes: u64,
    pub(crate) manifest_sha256: &'a [u8; HASH_BYTES],
}

pub(crate) struct Output {
    quiet: bool,
}

impl Output {
    pub(crate) const fn new(quiet: bool) -> Self {
        Self { quiet }
    }

    pub(crate) fn share_hint(&self) {
        emit_line(SHARE_HINT);
    }

    pub(crate) fn scanning(&self, bytes: u64) {
        if !progress_suppressed(self.quiet) {
            emit_line(&format!("Scanning bytes={bytes}"));
        }
    }

    pub(crate) fn progress(&self, progress: &ProgressSnapshot) {
        if !progress_suppressed(self.quiet) {
            emit_line(&render_progress(progress));
        }
    }

    #[allow(dead_code)]
    pub(crate) fn send_summary(&self, summary: &SendSummary<'_>) {
        emit_raw(&render_send_summary(summary));
    }

    pub(crate) fn receive_summary(&self, summary: &ReceiveSummary<'_>) {
        emit_raw(&render_receive_summary(summary));
    }

    pub(crate) fn complete(&self, completion: &Completion<'_>) {
        emit_line(&render_complete(completion));
    }

    #[allow(dead_code)]
    pub(crate) fn cleanup_warning(&self, path: &Path) {
        emit_line(&format!(
            "W_CLEANUP could not fully clean staging directory {}; \
             remove leftovers manually after confirming no transfer is active",
            quote_path(path)
        ));
    }

    pub(crate) fn error(&self, error: &AppError) {
        emit_line(&error.to_string());
    }
}

fn render_progress(progress: &ProgressSnapshot) -> String {
    format!(
        "Progress file={}/{} bytes={}/{} Bps={}",
        progress.file_index, progress.file_count, progress.done_bytes, progress.total_bytes, progress.bytes_per_second
    )
}

#[allow(dead_code)]
fn render_send_summary(summary: &SendSummary<'_>) -> String {
    format!(
        "Mode: {}\nRoot: {}\nFiles: {}\nDirectories: {}\nBytes: {}\n{SEND_PROMPT}",
        summary.mode.label(),
        quote_text(summary.root_name),
        summary.files,
        summary.dirs,
        summary.total_bytes
    )
}

fn render_receive_summary(summary: &ReceiveSummary<'_>) -> String {
    let resume = if summary.resumed { "yes" } else { "no" };
    format!(
        "Mode: {}\nRoot: {}\nFiles: {}\nDirectories: {}\nBytes: {}\nFinal path: {}\n\
         Resume: {resume}\n",
        summary.mode.label(),
        quote_text(summary.root_name),
        summary.files,
        summary.dirs,
        summary.total_bytes,
        quote_path(summary.final_path)
    )
}

fn render_complete(completion: &Completion<'_>) -> String {
    let digest = *completion.manifest_sha256;
    let sha256 = Sha256Digest::from_bytes(digest).to_hex();
    format!(
        "Complete files={} dirs={} bytes={} resumed={} transferred={} sha256={sha256}",
        completion.files,
        completion.dirs,
        completion.total_bytes,
        completion.resumed_bytes,
        completion.transferred_bytes
    )
}

fn emit_line(line: &str) {
    let mut stderr = io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
    let _ = stderr.flush();
}

fn emit_raw(text: &str) {
    let mut stderr = io::stderr().lock();
    let _ = stderr.write_all(text.as_bytes());
    let _ = stderr.flush();
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        Completion, ProgressSnapshot, ReceiveSummary, SendSummary, SummaryMode, render_complete, render_progress,
        render_receive_summary, render_send_summary,
    };
    use crate::limits::HASH_BYTES;

    #[test]
    fn renders_progress_and_summaries() {
        let progress = ProgressSnapshot {
            file_index: 2,
            file_count: 5,
            done_bytes: 1_000,
            total_bytes: 9_000,
            bytes_per_second: 321,
        };
        assert_eq!(render_progress(&progress), "Progress file=2/5 bytes=1000/9000 Bps=321");
        let send = SendSummary {
            mode: SummaryMode::Direct,
            root_name: "bad\n\"root",
            files: 2,
            dirs: 1,
            total_bytes: 42,
        };
        let rendered = render_send_summary(&send);
        assert!(rendered.contains("Root: \"bad\\n\\\"root\"\n"));
        assert!(rendered.ends_with("Send to the paired receiver? [y/N] "));
        let receive = ReceiveSummary {
            mode: SummaryMode::Relay,
            root_name: "demo",
            files: 0,
            dirs: 1,
            total_bytes: 0,
            final_path: Path::new("/tmp/destination"),
            resumed: true,
        };
        let rendered = render_receive_summary(&receive);
        assert!(rendered.contains("Final path: \"/tmp/destination\"\n"));
        assert!(rendered.ends_with("Resume: yes\n"));
    }

    #[test]
    fn renders_complete() {
        let digest = [0xabu8; HASH_BYTES];
        let completion = Completion {
            files: 5,
            dirs: 3,
            total_bytes: 1_024,
            resumed_bytes: 256,
            transferred_bytes: 768,
            manifest_sha256: &digest,
        };
        assert_eq!(
            render_complete(&completion),
            format!(
                "Complete files=5 dirs=3 bytes=1024 resumed=256 transferred=768 sha256={}",
                "ab".repeat(HASH_BYTES)
            )
        );
    }
}
