//! Platform dispatch for filesystem checks, sync, and atomic commit.
#![allow(dead_code, unused_imports)]

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::Path;

use crate::error::AppError;
#[cfg(windows)]
use crate::error::ErrorCode;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(not(any(unix, windows)))]
compile_error!("phrase-ferry supports only Unix and Windows targets");

// Unix implementations.
#[cfg(unix)]
pub(crate) use unix::open_read_write_nofollow as open_existing_private_file;
#[cfg(unix)]
pub(crate) use unix::{
    is_directory, is_regular_file, is_regular_file_with_single_link, open_read_nofollow, open_read_write_nofollow,
    rename_noreplace,
};

#[cfg(unix)]
pub(crate) fn is_link_or_reparse(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(unix)]
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(unix)]
pub(crate) fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(unix)]
pub(crate) fn ensure_regular_single_link(file: &File) -> io::Result<()> {
    if is_regular_file_with_single_link(file)? {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "handle is not a single-link regular file",
        ))
    }
}

#[cfg(unix)]
pub(crate) fn link_count(file: &File) -> io::Result<u64> {
    Ok(file.metadata()?.nlink())
}

#[cfg(unix)]
pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

// Windows implementations.
#[cfg(windows)]
pub(crate) fn is_regular_file(metadata: &Metadata) -> bool {
    metadata.file_type().is_file() && !windows::is_link_or_reparse(metadata)
}

#[cfg(windows)]
pub(crate) fn is_directory(metadata: &Metadata) -> bool {
    metadata.file_type().is_dir() && !windows::is_link_or_reparse(metadata)
}

#[cfg(windows)]
pub(crate) use windows::is_link_or_reparse;

#[cfg(windows)]
pub(crate) fn open_read_nofollow(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(windows)]
pub(crate) fn open_read_write_nofollow(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(windows)]
pub(crate) use windows::create_private_dir;
#[cfg(windows)]
pub(crate) use windows::create_private_file;
#[cfg(windows)]
pub(crate) use windows::ensure_regular_single_link;
#[cfg(windows)]
pub(crate) use windows::file_link_count as link_count;
#[cfg(windows)]
pub(crate) use windows::open_existing_private_file;
#[cfg(windows)]
pub(crate) use windows::sync_directory;

#[cfg(windows)]
pub(crate) fn is_regular_file_with_single_link(file: &File) -> io::Result<bool> {
    match windows::ensure_regular_single_link(file) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
pub(crate) fn rename_noreplace(source: &Path, destination: &Path) -> Result<(), AppError> {
    match windows::rename_noreplace(source, destination) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(AppError::with_path(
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

// Compatibility names used by higher-level filesystem code.
pub(crate) use self::create_private_dir as create_private_directory;
pub(crate) use self::create_private_file as create_new_private_file;
pub(crate) use self::ensure_regular_single_link as ensure_single_link;
pub(crate) use self::is_link_or_reparse as is_reparse;
pub(crate) use self::is_link_or_reparse as is_reparse_point;
pub(crate) use self::link_count as file_link_count;
pub(crate) use self::open_existing_private_file as open_private_file;
pub(crate) use self::rename_noreplace as rename_no_replace;
pub(crate) use self::sync_directory as sync_dir;
