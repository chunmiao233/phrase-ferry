#![allow(dead_code)]
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind as K, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path as P, PathBuf as PB};

use crate::error::{AppError as A, ErrorCode as E};
use crate::fsutil::{ExpectedNode, OutputDirectory, TreeKind};
use crate::manifest::{Manifest, Sha256Digest};
use crate::path::RelativePath as RP;
use crate::sys;

type R<T> = Result<T, A>;
const MANIFEST_FILE: &str = "manifest.json";
const PAYLOAD_DIR: &str = "payload";
const STAGE_PREFIX: &str = ".phrase-ferry-";
const STAGE_SUFFIX: &str = ".part";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CommitOutcome {
    pub(crate) cleanup_warning: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ResumeTreeView {
    files: BTreeMap<String, u64>,
}

impl ResumeTreeView {
    pub(crate) fn staged_file_size(&self, path: &RP) -> Option<u64> {
        self.files.get::<str>(path.as_str()).copied()
    }
}

pub(crate) type StagedTreeView = ResumeTreeView;
pub(crate) type StagedResumeView = ResumeTreeView;
pub(crate) type TreeView = ResumeTreeView;

pub(crate) struct StagedFile(File, PB, u64, u64, bool);

impl StagedFile {
    pub(crate) fn was_existing(&self) -> bool {
        self.4
    }

    pub(crate) fn len(&self) -> u64 {
        self.2
    }

    pub(crate) fn path(&self) -> &P {
        &self.1
    }

    pub(crate) fn file_mut(&mut self) -> &mut File {
        &mut self.0
    }

    pub(crate) fn write_at(&mut self, offset: u64, data: &[u8]) -> R<()> {
        if offset != self.2 {
            return Err(die(E::Protocol, "non-contiguous staged write"));
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| die(E::Protocol, "staged offset overflow"))?;
        if end > self.3 {
            return Err(die(E::Protocol, "staged write exceeds expected file size"));
        }
        self.0
            .seek(SeekFrom::Start(offset))
            .map_err(|_| io_e("Cannot seek staged file:", &self.1))?;
        self.0
            .write_all(data)
            .map_err(|_| io_e("Cannot write staged file:", &self.1))?;
        self.2 = end;
        Ok(())
    }

    pub(crate) fn truncate_to_prefix(&mut self, len: u64) -> R<()> {
        if len > self.2 {
            return Err(die(E::Protocol, "cannot extend a staged file by truncation"));
        }
        self.0
            .set_len(len)
            .map_err(|_| io_e("Cannot truncate staged file:", &self.1))?;
        self.2 = len;
        Ok(())
    }

    pub(crate) fn sync_all(&self) -> R<()> {
        self.0.sync_all().map_err(|_| io_e("Cannot sync staged file:", &self.1))
    }
}

pub(crate) struct StagedBatch {
    output_root: PB,
    stage_dir: PB,
    manifest_bytes: Vec<u8>,
    root_name: String,
    _manifest_file: File,
}

impl StagedBatch {
    pub(crate) fn create_new<B: AsRef<[u8]>>(output: &OutputDirectory, bytes: B) -> R<Self> {
        let manifest_bytes = bytes.as_ref().to_vec();
        let (root, stage_dir, root_name) = batch_paths(output, &manifest_bytes)?;
        output.ensure_stage_available(&manifest_bytes)?;
        create_private_dir(&stage_dir)?;
        let manifest_path = stage_dir.join(MANIFEST_FILE);
        let result = (|| -> R<Self> {
            let mut file = create_private_file(&manifest_path)?;
            lock_manifest(&file, &manifest_path)?;
            file.write_all(&manifest_bytes)
                .map_err(|_| io_e("Cannot write staged manifest:", &manifest_path))?;
            file.sync_all()
                .map_err(|_| io_e("Cannot sync staged manifest:", &manifest_path))?;
            Ok(Self {
                output_root: root,
                stage_dir: stage_dir.clone(),
                manifest_bytes,
                root_name,
                _manifest_file: file,
            })
        })();
        if result.is_err() {
            let _ = fs::remove_file(&manifest_path);
            let _ = fs::remove_dir(&stage_dir);
        }
        result
    }

    pub(crate) fn open_resume<B: AsRef<[u8]>>(output: &OutputDirectory, bytes: B) -> R<Self> {
        let manifest_bytes = bytes.as_ref().to_vec();
        let (root, stage_dir, root_name) = batch_paths(output, &manifest_bytes)?;
        ensure_real_dir(&stage_dir)?;
        let manifest_path = stage_dir.join(MANIFEST_FILE);
        let linked = fs::symlink_metadata(&manifest_path)
            .map_err(|_| res_e("Cannot inspect staged manifest:", &manifest_path))?;
        check_regular(&linked, "staged manifest is not a regular file")?;
        let mut file = sys::open_existing_private_file(&manifest_path)
            .map_err(|_| res_e("Cannot open staged manifest:", &manifest_path))?;
        lock_manifest(&file, &manifest_path)?;
        let metadata = file
            .metadata()
            .map_err(|_| res_e("Cannot inspect staged manifest:", &manifest_path))?;
        check_regular(&metadata, "staged manifest is not a regular file")?;
        if metadata.len() != manifest_bytes.len() as u64 {
            return Err(die(E::Resume, "staged manifest does not match requested bytes"));
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|_| res_e("Cannot read staged manifest:", &manifest_path))?;
        let mut stored = Vec::with_capacity(manifest_bytes.len());
        file.read_to_end(&mut stored)
            .map_err(|_| res_e("Cannot read staged manifest:", &manifest_path))?;
        if stored != manifest_bytes {
            return Err(die(E::Resume, "staged manifest does not match requested bytes"));
        }
        Ok(Self {
            output_root: root,
            stage_dir,
            manifest_bytes,
            root_name,
            _manifest_file: file,
        })
    }

    pub(crate) fn verify_resume_tree(&self, expected: &[ExpectedNode]) -> R<ResumeTreeView> {
        self.verify_tree(expected, false)
    }

    pub(crate) fn verify_finished_tree(&self, expected: &[ExpectedNode]) -> R<()> {
        self.verify_tree(expected, true).map(|_| ())
    }

    fn verify_tree(&self, expected: &[ExpectedNode], complete: bool) -> R<ResumeTreeView> {
        let payload = self.stage_dir.join(PAYLOAD_DIR);
        let scanned = crate::fsutil::scan_tree(&payload, expected, complete, || Ok::<(), A>(()))?;
        let mut files = BTreeMap::new();
        for node in expected {
            if matches!(node.kind, TreeKind::File)
                && let Some(size) = scanned.staged_file_size(&node.path)
            {
                files.insert(node.path.as_str().to_owned(), size);
            }
        }
        Ok(ResumeTreeView { files })
    }

    pub(crate) fn ensure_payload_directory(&self, path: &RP) -> R<()> {
        let (is_root, rest) = split_under_root(&self.root_name, path)?;
        let payload = self.stage_dir.join(PAYLOAD_DIR);
        ensure_payload_base(&payload)?;
        if !is_root {
            walk_dirs(&payload, rest, true)?;
        }
        Ok(())
    }

    pub(crate) fn open_or_create_file(&self, path: &RP, expected_size: u64) -> R<StagedFile> {
        let (is_root, rest) = split_under_root(&self.root_name, path)?;
        let payload = self.stage_dir.join(PAYLOAD_DIR);
        let target = if is_root {
            payload
        } else {
            ensure_payload_base(&payload)?;
            walk_dirs(&payload, rest, false)?
        };
        let (file, existing, len) = match fs::symlink_metadata(&target) {
            Ok(metadata) => {
                staged_file_len(&target, &metadata, expected_size)?;
                let file =
                    sys::open_existing_private_file(&target).map_err(|_| io_e("Cannot open staged file:", &target))?;
                let opened = file
                    .metadata()
                    .map_err(|_| io_e("Cannot inspect staged file:", &target))?;
                let len = staged_file_len(&target, &opened, expected_size)?;
                (file, true, len)
            }
            Err(error) if error.kind() == K::NotFound => (create_private_file(&target)?, false, 0),
            Err(_) => return Err(io_e("Cannot inspect staged file:", &target)),
        };
        Ok(StagedFile(file, target, len, expected_size, existing))
    }

    pub(crate) fn commit(&self, destination: &str) -> R<CommitOutcome> {
        let parsed = RP::parse(destination.to_owned())?;
        if parsed.as_str() != self.root_name {
            return Err(die(E::Path, "Final destination does not match manifest root"));
        }
        let final_path = self.output_root.join(destination);
        match fs::symlink_metadata(&final_path) {
            Ok(_) => return Err(ex_e("Final destination already exists:", &final_path)),
            Err(error) if error.kind() == K::NotFound => {}
            Err(_) => return Err(io_e("Cannot inspect final destination:", &final_path)),
        }
        let payload = self.stage_dir.join(PAYLOAD_DIR);
        let metadata =
            fs::symlink_metadata(&payload).map_err(|_| res_e("Expected staged payload is missing:", &payload))?;
        if sys::is_link_or_reparse(&metadata) {
            return Err(path_e("Staged payload must not be a link:", &payload));
        }
        if metadata.file_type().is_file() {
            ensure_single_link(&metadata)?;
        } else if !metadata.file_type().is_dir() {
            return Err(path_e("Staged payload is not a regular file or directory:", &payload));
        }
        sys::rename_noreplace(&payload, &final_path)?;
        let cleanup_warning =
            remove_warning(&self.stage_dir.join(MANIFEST_FILE), false) | remove_warning(&self.stage_dir, true);
        Ok(CommitOutcome { cleanup_warning })
    }

    pub(crate) fn stage_dir(&self) -> &P {
        &self.stage_dir
    }

    pub(crate) fn manifest_bytes(&self) -> &[u8] {
        &self.manifest_bytes
    }
}

fn die(code: E, message: &str) -> A {
    A::new(code, message)
}

fn io_e(prefix: &str, path: &P) -> A {
    A::with_path(E::Io, prefix, path)
}

fn res_e(prefix: &str, path: &P) -> A {
    A::with_path(E::Resume, prefix, path)
}

fn path_e(prefix: &str, path: &P) -> A {
    A::with_path(E::Path, prefix, path)
}

fn ex_e(prefix: &str, path: &P) -> A {
    A::with_path(E::Exists, prefix, path)
}

fn batch_paths(output: &OutputDirectory, manifest_bytes: &[u8]) -> R<(PB, PB, String)> {
    let manifest = Manifest::from_json_bytes(manifest_bytes)?;
    let root_name = manifest.root_name().to_owned();
    let destination = output.ensure_final_absent(&root_name)?;
    let output_root = destination
        .parent()
        .ok_or_else(|| die(E::Resume, "Output directory has no parent path"))?
        .to_path_buf();
    let digest = Sha256Digest::of(manifest_bytes);
    let name = format!("{STAGE_PREFIX}{}{STAGE_SUFFIX}", digest.to_hex());
    let stage_dir = output_root.join(name);
    Ok((output_root, stage_dir, root_name))
}

#[cfg(unix)]
fn create_private_dir(path: &P) -> R<()> {
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder
        .create(path)
        .map_err(|_| io_e("Cannot create staged directory:", path))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|_| io_e("Cannot secure staged directory:", path))
}

#[cfg(not(unix))]
fn create_private_dir(path: &P) -> R<()> {
    fs::create_dir(path).map_err(|_| io_e("Cannot create staged directory:", path))
}

fn create_private_file(path: &P) -> R<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let file = options.open(path).map_err(|error| {
        if error.kind() == K::AlreadyExists {
            ex_e("Staged path already exists:", path)
        } else {
            io_e("Cannot create staged file:", path)
        }
    })?;
    #[cfg(unix)]
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| die(E::Io, "Cannot secure staging file permissions"))?;
    Ok(file)
}

fn lock_manifest(file: &File, path: &P) -> R<()> {
    file.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => A::with_path(E::Busy, "Staging batch is already locked:", path),
        _ => io_e("Cannot lock staged manifest:", path),
    })
}

fn ensure_real_dir(path: &P) -> R<()> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| res_e("Staging directory is missing or unreadable:", path))?;
    if sys::is_link_or_reparse(&metadata) || !metadata.file_type().is_dir() {
        return Err(res_e("Expected a real staging directory:", path));
    }
    Ok(())
}

fn ensure_payload_base(path: &P) -> R<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() && !sys::is_link_or_reparse(&metadata) => Ok(()),
        Ok(_) => Err(path_e("Staged payload is not a real directory:", path)),
        Err(error) if error.kind() == K::NotFound => create_private_dir(path),
        Err(_) => Err(io_e("Cannot inspect staged payload:", path)),
    }
}

fn ensure_single_link(metadata: &fs::Metadata) -> R<()> {
    #[cfg(unix)]
    if metadata.nlink() != 1 {
        return Err(die(E::Path, "Staging file has unexpected hard links"));
    }
    #[cfg(not(unix))]
    let _ = metadata;
    Ok(())
}

fn check_regular(metadata: &fs::Metadata, message: &str) -> R<()> {
    if sys::is_link_or_reparse(metadata) || !metadata.file_type().is_file() {
        return Err(die(E::Resume, message));
    }
    ensure_single_link(metadata)
}

fn staged_file_len(path: &P, metadata: &fs::Metadata, expected: u64) -> R<u64> {
    if sys::is_link_or_reparse(metadata) || !metadata.file_type().is_file() {
        return Err(path_e("Staged path is not a regular file:", path));
    }
    ensure_single_link(metadata)?;
    if metadata.len() > expected {
        return Err(die(E::Resume, "staged file exceeds expected size"));
    }
    Ok(metadata.len())
}

fn split_under_root<'a>(root: &str, path: &'a RP) -> R<(bool, &'a str)> {
    let raw = path.as_str();
    if raw == root {
        return Ok((true, ""));
    }
    if let Some(rest) = raw.strip_prefix(root).and_then(|value| value.strip_prefix('/'))
        && !rest.is_empty()
        && !rest.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Ok((false, rest));
    }
    Err(die(E::Path, "Staged path is outside the manifest root"))
}

fn walk_dirs(base: &P, relative: &str, include_last: bool) -> R<PB> {
    if relative.is_empty() {
        return Err(die(E::Resume, "empty staged path"));
    }
    let parts: Vec<&str> = relative.split('/').collect();
    if parts.iter().any(|part| matches!(*part, "" | "." | "..")) {
        return Err(die(E::Path, "Invalid staged relative path"));
    }
    let count = parts.len();
    let mut current = base.to_path_buf();
    for (index, part) in parts.into_iter().enumerate() {
        current.push(part);
        if !include_last && index + 1 == count {
            return Ok(current);
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_dir() && !sys::is_link_or_reparse(&metadata) => {}
            Ok(_) => return Err(path_e("Staged path is not a real directory:", &current)),
            Err(error) if error.kind() == K::NotFound => create_private_dir(&current)?,
            Err(_) => return Err(io_e("Cannot inspect staged directory:", &current)),
        }
    }
    Ok(current)
}

fn remove_warning(path: &P, is_dir: bool) -> bool {
    let result = if is_dir {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Ok(()) => false,
        Err(error) => error.kind() != K::NotFound,
    }
}
