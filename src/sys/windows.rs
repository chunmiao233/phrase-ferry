#![cfg(windows)]
#![allow(unused_imports)]
//! Windows filesystem adaptation: non-overwriting rename and handle checks.

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle, MoveFileW,
};

const LINK_OR_REPARSE: u32 = FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE;
const ZERO_FILETIME: FILETIME = FILETIME {
    dwLowDateTime: 0,
    dwHighDateTime: 0,
};

fn error(kind: io::ErrorKind, message: &'static str) -> io::Error {
    io::Error::new(kind, message)
}

fn existing_error() -> io::Error {
    error(io::ErrorKind::AlreadyExists, "destination already exists")
}

fn cross_device_error() -> io::Error {
    error(io::ErrorKind::CrossesDevices, "cross-volume rename is not allowed")
}

/// Exclusively create a directory; private permissions are inherited.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

/// Exclusively create a private read/write file.
pub(crate) fn create_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create_new(true).open(path)
}

/// Open a staged file without following a final reparse point.
pub(crate) fn open_existing_private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Return whether metadata identifies a symlink or reparse point.
pub(crate) fn is_link_or_reparse(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink() || (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

type RawInfo = (u32, u32, u32);

fn handle_information(file: &File) -> io::Result<RawInfo> {
    let mut raw = BY_HANDLE_FILE_INFORMATION {
        dwFileAttributes: 0,
        ftCreationTime: ZERO_FILETIME,
        ftLastAccessTime: ZERO_FILETIME,
        ftLastWriteTime: ZERO_FILETIME,
        dwVolumeSerialNumber: 0,
        nFileSizeHigh: 0,
        nFileSizeLow: 0,
        nNumberOfLinks: 0,
        nFileIndexHigh: 0,
        nFileIndexLow: 0,
    };

    // SAFETY: `file` owns a valid handle for this borrow; `raw` is a live,
    // initialized, uniquely borrowed output buffer. The synchronous call
    // writes it only through `raw`; no pointer escapes.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((raw.dwFileAttributes, raw.dwVolumeSerialNumber, raw.nNumberOfLinks))
}

/// Return the link count for an open file handle.
pub(crate) fn file_link_count(file: &File) -> io::Result<u64> {
    Ok(u64::from(handle_information(file)?.2))
}

/// Verify that an open handle is a plain regular file with one link.
pub(crate) fn ensure_regular_single_link(file: &File) -> io::Result<()> {
    let (attributes, _, links) = handle_information(file)?;
    if attributes & (FILE_ATTRIBUTE_DIRECTORY | LINK_OR_REPARSE) != 0 || links != 1 {
        return Err(error(
            io::ErrorKind::InvalidData,
            "handle is not a single-link regular file",
        ));
    }
    Ok(())
}

fn path_information(path: &Path) -> io::Result<RawInfo> {
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    handle_information(&handle)
}

fn ensure_rename_endpoints(source: &Path, destination_parent: &Path) -> io::Result<()> {
    let (source_attributes, source_volume, _) = path_information(source)?;
    if source_attributes & LINK_OR_REPARSE != 0 {
        return Err(error(
            io::ErrorKind::InvalidInput,
            "rename source is not a plain local entry",
        ));
    }

    let (parent_attributes, parent_volume, _) = path_information(destination_parent)?;
    let wanted = FILE_ATTRIBUTE_DIRECTORY;
    if parent_attributes & (LINK_OR_REPARSE | wanted) != wanted {
        return Err(error(
            io::ErrorKind::InvalidInput,
            "destination parent is not a plain local directory",
        ));
    }
    if source_volume != parent_volume {
        return Err(cross_device_error());
    }
    Ok(())
}

fn destination_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn wide_move_path(path: &Path) -> io::Result<Vec<u16>> {
    let absolute = std::path::absolute(path)?;
    let mut units: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return Err(error(
            io::ErrorKind::InvalidInput,
            "path contains an embedded NUL code unit",
        ));
    }

    for unit in &mut units {
        if *unit == u16::from(b'/') {
            *unit = u16::from(b'\\');
        }
    }

    let backslash = u16::from(b'\\');
    let is_verbatim = units.len() >= 4
        && units[0] == backslash
        && units[1] == backslash
        && (units[2] == u16::from(b'?') || units[2] == u16::from(b'.'))
        && units[3] == backslash;
    if !is_verbatim {
        let unc = units.len() >= 2 && units[0] == backslash && units[1] == backslash;
        let (prefix, skip) = if unc { ("\\\\?\\UNC\\", 2) } else { ("\\\\?\\", 0) };
        let mut prefixed: Vec<u16> = prefix.encode_utf16().collect();
        prefixed.extend_from_slice(&units[skip..]);
        units = prefixed;
    }
    units.push(0);
    Ok(units)
}

fn normalize_move_error(error: io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(80) | Some(183) => existing_error(),
        Some(17) => cross_device_error(),
        _ => error,
    }
}

/// Atomically rename without replacing a destination or crossing volumes.
pub(crate) fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(destination) {
        Ok(_) => return Err(existing_error()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let parent = destination_parent(destination);
    ensure_rename_endpoints(source, parent)?;

    let source_wide = wide_move_path(source)?;
    let destination_wide = wide_move_path(destination)?;

    // SAFETY: Both buffers own NUL-terminated wide paths, stay alive and
    // unmodified through this call, and retain no pointers.
    if unsafe { MoveFileW(source_wide.as_ptr(), destination_wide.as_ptr()) } == 0 {
        let error = io::Error::last_os_error();
        if std::fs::symlink_metadata(destination).is_ok() {
            return Err(existing_error());
        }
        return Err(normalize_move_error(error));
    }
    Ok(())
}

/// Windows has no extra directory sync operation in the allowed API set.
pub(crate) fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

pub(crate) use self::create_private_dir as create_private_directory;
pub(crate) use self::create_private_file as create_new_private_file;
pub(crate) use self::ensure_regular_single_link as ensure_single_link;
pub(crate) use self::file_link_count as link_count;
pub(crate) use self::is_link_or_reparse as is_reparse;
pub(crate) use self::is_link_or_reparse as is_reparse_point;
pub(crate) use self::open_existing_private_file as open_private_file;
pub(crate) use self::rename_noreplace as rename_no_replace;
pub(crate) use self::sync_directory as sync_dir;
