use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::error::{AppError, ErrorCode as E, quote_text};
use crate::limits::{HASH_BYTES, MAX_MANIFEST_ENTRIES, MAX_RELATIVE_PATH_BYTES};
use crate::manifest::Sha256Digest;
use crate::path::RelativePath;
use crate::sys;

#[allow(unused_imports)]
pub(crate) use crate::staging::StagedBatch;

const STAGE_PREFIX: &str = ".phrase-ferry-";
const STAGE_SUFFIX: &str = ".part";

pub trait StageIdentity {
    fn stage_hex(&self) -> String;
}

macro_rules! stage_identity {
    ($ty:ty, |$this:ident| $body:expr) => {
        impl StageIdentity for $ty {
            fn stage_hex(&self) -> String {
                let $this = self;
                $body
            }
        }
    };
}

stage_identity!(Sha256Digest, |s| s.to_hex());
stage_identity!([u8; HASH_BYTES], |s| Sha256Digest::from_bytes(*s).to_hex());
stage_identity!([u8], |s| stage_hex_from_bytes(s));
stage_identity!(Vec<u8>, |s| stage_hex_from_bytes(s.as_slice()));
stage_identity!(String, |s| stage_hex_from_str(s.as_str()));
stage_identity!(str, |s| stage_hex_from_str(s));

fn stage_hex_from_bytes(bytes: &[u8]) -> String {
    if bytes.len() == HASH_BYTES {
        let mut raw = [0u8; HASH_BYTES];
        raw.copy_from_slice(bytes);
        return Sha256Digest::from_bytes(raw).to_hex();
    }
    if bytes.len() == HASH_BYTES * 2 && bytes.iter().all(u8::is_ascii_hexdigit) {
        let mut normalized = String::with_capacity(bytes.len());
        for &byte in bytes {
            normalized.push((byte as char).to_ascii_lowercase());
        }
        return normalized;
    }
    Sha256Digest::of(bytes).to_hex()
}

fn stage_hex_from_str(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() == HASH_BYTES * 2 && bytes.iter().all(u8::is_ascii_hexdigit) {
        value.to_ascii_lowercase()
    } else {
        Sha256Digest::of(bytes).to_hex()
    }
}

pub fn stage_path<O: AsRef<Path>, D: StageIdentity + ?Sized>(output: O, id: &D) -> PathBuf {
    let hex = id.stage_hex();
    let base = output.as_ref();
    base.join(format!("{STAGE_PREFIX}{hex}{STAGE_SUFFIX}"))
}

fn pe(code: E, msg: &str, path: &Path) -> AppError {
    AppError::with_path(code, msg, path)
}

#[cfg(unix)]
fn metadata_readonly(md: &fs::Metadata) -> bool {
    md.permissions().readonly()
}

#[cfg(not(unix))]
fn metadata_readonly(_md: &fs::Metadata) -> bool {
    false
}

#[derive(Clone)]
pub struct OutputDirectory {
    path: PathBuf,
}

impl OutputDirectory {
    pub fn resolve(path: &Path) -> Result<Self, AppError> {
        let probe: PathBuf = path.components().collect();
        let md = fs::symlink_metadata(&probe).map_err(|_| pe(E::Io, "Cannot inspect output directory", path))?;
        if sys::is_link_or_reparse(&md) {
            return Err(pe(E::Path, "Output directory must not be a link", path));
        }
        if !sys::is_directory(&md) {
            return Err(pe(E::Io, "Output path is not a directory", path));
        }
        let canonical = fs::canonicalize(&probe).map_err(|_| pe(E::Io, "Cannot resolve output directory", path))?;
        let md =
            fs::symlink_metadata(&canonical).map_err(|_| pe(E::Io, "Cannot inspect output directory", &canonical))?;
        if sys::is_link_or_reparse(&md) || !sys::is_directory(&md) {
            return Err(pe(E::Io, "Invalid output directory", &canonical));
        }
        if metadata_readonly(&md) {
            return Err(pe(E::Io, "Output directory is not writable", path));
        }
        Ok(Self { path: canonical })
    }

    #[allow(dead_code)]
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    pub fn ensure_final_absent(&self, root_name: &str) -> Result<PathBuf, AppError> {
        if matches!(root_name, "" | "." | "..") || root_name.contains('/') || root_name.contains('\\') {
            return Err(AppError::new(E::Path, "Invalid final root name"));
        }
        let path = self.path.join(root_name);
        match fs::symlink_metadata(&path) {
            Ok(_) => Err(pe(E::Exists, "Final destination already exists", &path)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(path),
            Err(_) => Err(pe(E::Io, "Cannot inspect final destination", &path)),
        }
    }

    #[allow(dead_code)]
    pub fn final_path(&self, root_name: &str) -> Result<PathBuf, AppError> {
        self.ensure_final_absent(root_name)
    }

    pub fn ensure_stage_available(&self, bytes: &[u8]) -> Result<(), AppError> {
        let digest = Sha256Digest::of(bytes);
        let path = stage_path(&self.path, &digest);
        match fs::symlink_metadata(&path) {
            Ok(_) => Err(pe(E::Partial, "A staging batch already exists", &path)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(pe(E::Io, "Cannot inspect staging path", &path)),
        }
    }
}

#[allow(dead_code)]
pub(crate) fn require_dir(path: &Path, missing: E) -> Result<(), AppError> {
    let md = match fs::symlink_metadata(path) {
        Ok(md) => md,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(pe(missing, "Required directory is missing", path));
        }
        Err(_) => return Err(pe(E::Io, "Cannot inspect directory", path)),
    };
    if sys::is_link_or_reparse(&md) || !sys::is_directory(&md) {
        return Err(pe(E::Path, "Expected a real directory", path));
    }
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn ensure_dir(path: &Path, allow_existing: bool) -> Result<(), AppError> {
    match fs::symlink_metadata(path) {
        Ok(_) if !allow_existing => Err(pe(E::Path, "Staging path already exists", path)),
        Ok(md) if sys::is_link_or_reparse(&md) || !sys::is_directory(&md) => {
            Err(pe(E::Path, "Expected a real directory", path))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => sys::create_private_dir(path).map_err(|err| {
            let code = match err.kind() {
                io::ErrorKind::AlreadyExists => E::Path,
                _ => E::Io,
            };
            pe(code, "Cannot create staging directory", path)
        }),
        Err(_) => Err(pe(E::Io, "Cannot inspect staging directory", path)),
    }
}

pub(crate) fn open_checked(path: &Path, update: bool) -> Result<Option<File>, AppError> {
    let md = match fs::symlink_metadata(path) {
        Ok(md) => md,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(pe(E::Io, "Cannot inspect staged file", path)),
    };
    if sys::is_link_or_reparse(&md) || !sys::is_regular_file(&md) {
        return Err(pe(E::Path, "Staged entry has the wrong type", path));
    }
    let opened = if update {
        sys::open_existing_private_file(path)
    } else {
        sys::open_read_nofollow(path)
    };
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(pe(E::Io, "Cannot open staged file", path)),
    };
    let single = sys::is_regular_file_with_single_link(&file)
        .map_err(|_| pe(E::Io, "Cannot inspect staged file handle", path))?;
    if !single {
        return Err(pe(E::Path, "Staged file has an invalid link count", path));
    }
    Ok(Some(file))
}

#[allow(dead_code)]
pub(crate) fn rm_best(path: &Path, dir: bool) -> bool {
    let result = if dir {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    };
    result.is_ok() || matches!(result, Err(e) if e.kind() == io::ErrorKind::NotFound)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeKind {
    File,
    Directory,
}

pub struct ExpectedNode {
    pub path: RelativePath,
    pub kind: TreeKind,
    pub size: u64,
}

#[derive(Default)]
pub struct ResumeView {
    sizes: BTreeMap<String, u64>,
}

impl ResumeView {
    pub fn staged_file_size(&self, path: &RelativePath) -> Option<u64> {
        self.sizes.get(key_after_root(path.as_str())).copied()
    }
}

#[derive(Clone, Copy)]
struct ExpectedSpec {
    kind: TreeKind,
    size: u64,
}

#[derive(Clone, Copy)]
enum ActualSpec {
    File(u64),
    Dir,
}

fn key_after_root(raw: &str) -> &str {
    raw.split_once('/').map_or("", |(_, rest)| rest)
}

pub(crate) fn scan_tree<P: FnMut() -> Result<(), AppError>>(
    payload: &Path,
    expected: &[ExpectedNode],
    complete: bool,
    mut pulse: P,
) -> Result<ResumeView, AppError> {
    let base = if complete { E::Io } else { E::Resume };
    if expected.is_empty() || expected.len() > MAX_MANIFEST_ENTRIES {
        return Err(AppError::new(base, "Manifest entry count is invalid"));
    }
    let root_name = expected[0].path.as_str();
    if root_name.is_empty() || root_name.contains('/') {
        return Err(AppError::new(base, "Manifest root must be one component"));
    }
    let prefix = format!("{root_name}/");
    let mut expected_map = BTreeMap::new();
    for node in expected {
        let raw = node.path.as_str();
        let key = if raw == root_name {
            String::new()
        } else if let Some(rest) = raw.strip_prefix(&prefix) {
            if rest.is_empty() {
                return Err(AppError::new(base, "Invalid staged manifest path"));
            }
            rest.to_owned()
        } else {
            return Err(AppError::new(base, "Staged manifest paths do not share one root"));
        };
        let spec = ExpectedSpec {
            kind: node.kind,
            size: node.size,
        };
        if expected_map.insert(key, spec).is_some() {
            return Err(AppError::new(base, "Duplicate staged manifest path"));
        }
    }

    let root_md = match fs::symlink_metadata(payload) {
        Ok(md) => md,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if complete {
                return Err(AppError::new(base, "Staged payload is missing"));
            }
            return Ok(ResumeView::default());
        }
        Err(_) => return Err(pe(base, "Cannot inspect staged payload", payload)),
    };
    if sys::is_link_or_reparse(&root_md) {
        return Err(pe(E::Path, "Staged payload must not be a link", payload));
    }

    let mut actual = BTreeMap::new();
    let mut count = 0usize;
    collect_actual(payload, "", &mut actual, &mut count, base, &mut pulse)?;

    let mut view = ResumeView::default();
    let mut matched = 0usize;
    for (key, actual_spec) in &actual {
        let Some(expected_spec) = expected_map.get(key) else {
            return Err(AppError::new(
                base,
                format!("Unexpected staged entry {}", quote_text(key)),
            ));
        };
        match (*actual_spec, expected_spec.kind) {
            (ActualSpec::Dir, TreeKind::Directory) => {
                matched += 1;
            }
            (ActualSpec::File(size), TreeKind::File) => {
                if complete {
                    if size != expected_spec.size {
                        return Err(AppError::new(E::Io, "Staged file length differs from manifest"));
                    }
                } else if size > expected_spec.size {
                    return Err(AppError::new(E::Resume, "Staged file is longer than manifest size"));
                }
                view.sizes.insert(key.clone(), size);
                matched += 1;
            }
            _ => {
                return Err(AppError::new(
                    base,
                    format!("Staged entry type mismatch at {}", quote_text(key)),
                ));
            }
        }
    }
    if complete && matched != expected_map.len() {
        return Err(AppError::new(E::Io, "Staged tree is incomplete"));
    }
    Ok(view)
}

fn collect_actual<P: FnMut() -> Result<(), AppError>>(
    path: &Path,
    key: &str,
    actual: &mut BTreeMap<String, ActualSpec>,
    count: &mut usize,
    base: E,
    pulse: &mut P,
) -> Result<(), AppError> {
    pulse()?;
    *count += 1;
    if *count > MAX_MANIFEST_ENTRIES {
        return Err(AppError::new(base, "Staged tree has too many entries"));
    }
    let md = fs::symlink_metadata(path).map_err(|_| pe(base, "Cannot inspect staged entry", path))?;
    if sys::is_link_or_reparse(&md) {
        return Err(pe(E::Path, "Staged tree contains a link", path));
    }
    if sys::is_directory(&md) {
        actual.insert(key.to_owned(), ActualSpec::Dir);
        let entries = fs::read_dir(path).map_err(|_| pe(base, "Cannot read staged directory", path))?;
        for entry in entries {
            let entry = entry.map_err(|_| pe(base, "Cannot read staged directory entry", path))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Err(pe(E::Path, "Non-UTF8 staged path", path));
            };
            let child_key = if key.is_empty() {
                name.to_owned()
            } else {
                format!("{key}/{name}")
            };
            if child_key.len() > MAX_RELATIVE_PATH_BYTES {
                return Err(pe(E::Path, "Staged path is too long", &entry.path()));
            }
            collect_actual(&entry.path(), &child_key, actual, count, base, pulse)?;
        }
        return Ok(());
    }
    if sys::is_regular_file(&md) {
        let Some(file) = open_checked(path, false)? else {
            return Err(pe(base, "Staged file disappeared", path));
        };
        let size = file
            .metadata()
            .map_err(|_| pe(base, "Cannot inspect staged file", path))?
            .len();
        actual.insert(key.to_owned(), ActualSpec::File(size));
        return Ok(());
    }
    Err(pe(E::Path, "Staged tree contains a special file", path))
}
