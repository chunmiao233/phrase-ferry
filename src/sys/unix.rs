//! Unix platform operations: no-replace atomic commit and file type/link checks.

use std::ffi::CString;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use rustix::fs::{CWD, OFlags, RenameFlags, renameat_with};
use rustix::io::Errno;

use crate::error::{AppError, ErrorCode};

/// Returns true only for a regular file. Symlinks and special files return false.
pub(crate) fn is_regular_file(metadata: &Metadata) -> bool {
    metadata.file_type().is_file()
}

/// Returns true only for a directory. Symlinks and special files return false.
pub(crate) fn is_directory(metadata: &Metadata) -> bool {
    metadata.file_type().is_dir()
}

/// Checks the opened file handle itself, avoiding path-following races.
/// Staging files must be regular files with exactly one hard link.
pub(crate) fn is_regular_file_with_single_link(file: &File) -> io::Result<bool> {
    let metadata = file.metadata()?;
    Ok(metadata.file_type().is_file() && metadata.nlink() == 1)
}

/// Opens an existing file for reading without following a final symlink.
pub(crate) fn open_read_nofollow(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).custom_flags(nofollow_flags()).open(path)
}

/// Opens an existing file for reading and writing without following a final symlink.
pub(crate) fn open_read_write_nofollow(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nofollow_flags())
        .open(path)
}

/// Atomically renames `source` to `destination` without replacing any existing entry.
///
/// Uses `rustix::fs::renameat_with` with `RenameFlags::NOREPLACE`; there is no
/// check-then-rename fallback. Collisions report `E_EXISTS`; cross-volume,
/// unsupported-file-system, and all other failures report `E_IO`.
pub(crate) fn rename_noreplace(source: &Path, destination: &Path) -> Result<(), AppError> {
    let source_c = to_c_string(source)?;
    let destination_c = to_c_string(destination)?;

    match renameat_with(
        CWD,
        source_c.as_c_str(),
        CWD,
        destination_c.as_c_str(),
        RenameFlags::NOREPLACE,
    ) {
        Ok(()) => Ok(()),
        Err(error) if error == Errno::EXIST => Err(AppError::with_path(
            ErrorCode::Exists,
            "Destination already exists:",
            destination,
        )),
        Err(_) => Err(AppError::with_path(
            ErrorCode::Io,
            "Atomic no-overwrite commit failed for",
            destination,
        )),
    }
}

fn nofollow_flags() -> i32 {
    // O_NONBLOCK prevents an unexpected FIFO from blocking before its handle
    // can be rejected by the regular-file check; it has no effect on regular files.
    (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32
}

fn to_c_string(path: &Path) -> Result<CString, AppError> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| AppError::new(ErrorCode::Io, "Local path contains a NUL byte and cannot be committed"))
}
