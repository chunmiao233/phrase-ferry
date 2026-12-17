use crate::error::ErrorCode::{Changed, Input, Internal, Limit, Protocol, Resume};
use crate::error::{AppError, ErrorCode};
use crate::limits::{
    CHUNK_BYTES, MAX_BUSY_INTERVAL, MAX_FILE_BYTES, MAX_MANIFEST_ENTRIES, MAX_PATH_DEPTH, MAX_RELATIVE_PATH_BYTES,
    MAX_TOTAL_BYTES, PROGRESS_INTERVAL,
};
use crate::manifest::{EntryKind, Manifest, ManifestEntry, Sha256Digest};
use crate::output::Output;
use crate::path::{RelativePath, extract_root_name, validate_os_component};
use crate::sys;
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Instant, SystemTime};
use walkdir::WalkDir;
type Res<T> = Result<T, AppError>;
type Dig = Sha256Digest;
type SourceFile = (PathBuf, Option<SystemTime>);
type Scan<'a> = (&'a Output, u64, Instant);
type Pending = (RelativePath, u64, Option<SourceFile>);
pub(crate) struct ScannedSource(Manifest, (Vec<u8>, Dig), Vec<Option<SourceFile>>);
impl ScannedSource {
    pub(crate) fn scan(source: &Path, output: &Output) -> Res<Self> {
        let root_name = extract_root_name(source)?;
        source_meta(source, false)?;
        let mut pending = enumerate(source, &root_name)?;
        pending.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        let mut buffer = vec![0u8; CHUNK_BYTES];
        let mut scan = (output, 0u64, Instant::now());
        output.scanning(0);
        let mut entries = Vec::with_capacity(pending.len());
        let mut files = Vec::with_capacity(pending.len());
        for (path, size, file) in pending {
            let sha256 = match &file {
                Some(info) => Some(hash_file(info, size, &mut buffer, &mut scan)?),
                None => None,
            };
            let kind = file.as_ref().map_or(EntryKind::Dir, |_| EntryKind::File);
            entries.push(ManifestEntry {
                path,
                kind,
                size,
                sha256,
            });
            files.push(file);
        }
        output.scanning(scan.1);
        let manifest = Manifest::new(entries)?;
        let manifest_bytes = manifest.to_json_bytes()?;
        let manifest_digest = Dig::of(&manifest_bytes);
        Ok(Self(manifest, (manifest_bytes, manifest_digest), files))
    }
    pub(crate) fn root_name(&self) -> &str {
        self.0.entries()[0].path.as_str()
    }
    pub(crate) fn manifest(&self) -> &Manifest {
        &self.0
    }
    pub(crate) fn manifest_bytes(&self) -> &[u8] {
        &self.1.0
    }
    pub(crate) fn manifest_digest(&self) -> &Dig {
        &self.1.1
    }
    pub(crate) fn begin_file_transfer<F: FnMut() -> Res<()>>(
        &self,
        index: usize,
        offset: u64,
        expected_prefix: &Dig,
        mut on_busy: F,
    ) -> Res<SourceTransfer> {
        let Some(file) = self.2.get(index).and_then(Option::as_ref) else {
            return Err(e(Protocol, "Requested index is not a file"));
        };
        let entry = &self.0.entries()[index];
        let Some(expected_digest) = entry.sha256 else {
            return Err(e(Protocol, "Requested file has no digest"));
        };
        let (size, block) = (entry.size, CHUNK_BYTES as u64);
        if offset > size || (offset != size && !offset.is_multiple_of(block)) {
            return Err(e(Protocol, "Requested source offset is invalid"));
        }
        let mut handle = open_existing_source(&file.0)?;
        verify_open_file(&file.0, &handle, size, file.1)?;
        let mut buffer = vec![0u8; CHUNK_BYTES];
        let mut hasher = Sha256::new();
        let mut remaining = offset;
        let interval = MAX_BUSY_INTERVAL / 2;
        let mut last_busy = Instant::now();
        while remaining > 0 {
            let take = remaining.min(block) as usize;
            read_exact_source(&mut handle, &mut buffer[..take], &file.0)?;
            hasher.update(&buffer[..take]);
            remaining -= take as u64;
            if last_busy.elapsed() >= interval {
                on_busy()?;
                last_busy = Instant::now();
            }
        }
        verify_open_file(&file.0, &handle, size, file.1)?;
        if Dig::from_bytes(hasher.clone().finalize().into()) != *expected_prefix {
            return Err(e(Resume, "Source prefix does not match"));
        }
        Ok(SourceTransfer(
            handle,
            file.clone(),
            size,
            expected_digest,
            offset,
            hasher,
            buffer,
        ))
    }
}
pub(crate) struct SourceTransfer(File, SourceFile, u64, Dig, u64, Sha256, Vec<u8>);
impl SourceTransfer {
    pub(crate) fn position(&self) -> u64 {
        self.4
    }
    pub(crate) fn read_next_chunk(&mut self) -> Res<Option<&[u8]>> {
        if self.4 == self.2 {
            return Ok(None);
        }
        let remaining = self.2 - self.4;
        let take = remaining.min(CHUNK_BYTES as u64) as usize;
        read_exact_source(&mut self.0, &mut self.6[..take], &self.1.0)?;
        self.5.update(&self.6[..take]);
        self.4 += take as u64;
        Ok(Some(&self.6[..take]))
    }
    pub(crate) fn verify_end(self) -> Res<Dig> {
        chk(self.4 == self.2, Internal, "Source transfer incomplete")?;
        verify_open_file(&self.1.0, &self.0, self.2, self.1.1)?;
        let digest = Dig::from_bytes(self.5.finalize().into());
        chk_path(digest == self.3, Changed, "Source changed:", &self.1.0)?;
        Ok(digest)
    }
}
fn enumerate(source: &Path, root_name: &str) -> Res<Vec<Pending>> {
    let mut entries = Vec::new();
    let mut total = 0u64;
    for item in WalkDir::new(source).follow_links(false) {
        let item = item.map_err(map_walk_error)?;
        let path = item.path();
        let meta = source_meta(path, true)?;
        let ok = !sys::is_link_or_reparse(&meta) && (sys::is_directory(&meta) || sys::is_regular_file(&meta));
        chk_path(ok, Input, "Source entry is unsupported:", path)?;
        chk(
            entries.len() < MAX_MANIFEST_ENTRIES,
            Limit,
            "Source tree exceeds entry limit",
        )?;
        let rel = build_relative_path(root_name, source, path)?;
        if sys::is_directory(&meta) {
            entries.push((rel, 0, None));
        } else {
            chk_path(meta.len() <= MAX_FILE_BYTES, Limit, "File exceeds size limit:", path)?;
            total += meta.len();
            chk(total <= MAX_TOTAL_BYTES, Limit, "Source tree exceeds total limit")?;
            let modified = meta.modified().ok();
            entries.push((rel, meta.len(), Some((path.to_path_buf(), modified))));
        }
    }
    Ok(entries)
}
fn build_relative_path(root: &str, source: &Path, entry: &Path) -> Res<RelativePath> {
    let native = entry.strip_prefix(source).unwrap_or(entry);
    let mut path = root.to_owned();
    let mut depth = 1usize;
    for component in native.components() {
        let Component::Normal(name) = component else {
            return Err(p(ErrorCode::Path, "Invalid source path component:", entry));
        };
        let name = validate_os_component(name, false)?;
        depth += 1;
        let fits = depth <= MAX_PATH_DEPTH && path.len() + name.len() < MAX_RELATIVE_PATH_BYTES;
        chk_path(fits, Limit, "Source path exceeds limit:", entry)?;
        path.push('/');
        path.push_str(&name);
    }
    RelativePath::parse(path)
}
fn hash_file(info: &SourceFile, size: u64, buf: &mut [u8], scan: &mut Scan<'_>) -> Res<Dig> {
    let (path, modified) = info;
    let mut file = open_existing_source(path)?;
    verify_open_file(path, &file, size, *modified)?;
    let mut hasher = Sha256::new();
    let mut remaining = size;
    while remaining > 0 {
        let take = remaining.min(buf.len() as u64) as usize;
        read_exact_source(&mut file, &mut buf[..take], path)?;
        hasher.update(&buf[..take]);
        remaining -= take as u64;
        scan.1 += take as u64;
        if scan.2.elapsed() >= PROGRESS_INTERVAL {
            scan.0.scanning(scan.1);
            scan.2 = Instant::now();
        }
    }
    verify_open_file(path, &file, size, *modified)?;
    Ok(Dig::from_bytes(hasher.finalize().into()))
}
fn read_exact_source(file: &mut File, buf: &mut [u8], path: &Path) -> Res<()> {
    file.read_exact(buf).map_err(|error| match error.kind() {
        io::ErrorKind::UnexpectedEof => p(Changed, "Source changed:", path),
        _ => p(Input, "Cannot read source file:", path),
    })
}
fn source_meta(path: &Path, missing_changed: bool) -> Res<Metadata> {
    fs::symlink_metadata(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound if missing_changed => p(Changed, "Source changed:", path),
        io::ErrorKind::NotFound => p(Input, "Source does not exist:", path),
        _ => p(Input, "Cannot access source path:", path),
    })
}
fn open_existing_source(path: &Path) -> Res<File> {
    if let Ok(file) = sys::open_read_nofollow(path) {
        return Ok(file);
    }
    let meta = source_meta(path, true)?;
    let ok = !sys::is_link_or_reparse(&meta) && sys::is_regular_file(&meta);
    chk_path(ok, Changed, "Source changed:", path)?;
    Err(p(Input, "Cannot open source file:", path))
}
fn verify_open_file(path: &Path, file: &File, size: u64, modified: Option<SystemTime>) -> Res<()> {
    let handle = file.metadata().map_err(|_| p(Changed, "Source changed:", path))?;
    let named = source_meta(path, true)?;
    for meta in [&handle, &named] {
        if sys::is_link_or_reparse(meta)
            || !sys::is_regular_file(meta)
            || meta.len() != size
            || meta.modified().ok() != modified
        {
            return Err(p(Changed, "Source changed:", path));
        }
    }
    #[cfg(unix)]
    if (handle.dev(), handle.ino()) != (named.dev(), named.ino()) {
        return Err(p(Changed, "Source changed:", path));
    }
    Ok(())
}
fn map_walk_error(error: walkdir::Error) -> AppError {
    let missing = error.io_error().is_some_and(|io| io.kind() == io::ErrorKind::NotFound);
    let (code, message) = match missing {
        true => (Changed, "Source tree changed while scanning:"),
        false => (Input, "Cannot read source tree entry:"),
    };
    error
        .path()
        .map_or_else(|| e(code, message), |path| p(code, message, path))
}
fn chk(ok: bool, code: ErrorCode, message: &'static str) -> Res<()> {
    ok.then_some(()).ok_or_else(|| e(code, message))
}
fn chk_path(ok: bool, code: ErrorCode, message: &'static str, path: &Path) -> Res<()> {
    ok.then_some(()).ok_or_else(|| p(code, message, path))
}
fn e(code: ErrorCode, message: &'static str) -> AppError {
    AppError::new(code, message)
}
fn p(code: ErrorCode, message: &'static str, path: &Path) -> AppError {
    AppError::with_path(code, message, path)
}
