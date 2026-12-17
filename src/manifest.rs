use crate::error::{
    AbortCode, AppError,
    ErrorCode::{self, Limit, Path, Protocol},
};
use crate::limits::*;
use crate::path::RelativePath;
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
type Res<T> = Result<T, AppError>;
type RawBody = Body<Vec<RawEntry>>;
fn err(code: ErrorCode, message: &'static str) -> AppError {
    AppError::new(code, message)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Sha256Digest([u8; HASH_BYTES]);
impl Sha256Digest {
    pub(crate) fn from_bytes(bytes: [u8; HASH_BYTES]) -> Self {
        Self(bytes)
    }
    pub(crate) fn as_bytes(&self) -> &[u8; HASH_BYTES] {
        &self.0
    }
    pub(crate) fn of(data: &[u8]) -> Self {
        Self(Sha256::digest(data).into())
    }
    pub(crate) fn parse_lower_hex(input: &str) -> Option<Self> {
        if input.len() != SHA256_HEX_BYTES || !input.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            return None;
        }
        let mut out = [0u8; HASH_BYTES];
        for (slot, pair) in out.iter_mut().zip(input.as_bytes().as_chunks::<2>().0) {
            *slot = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(Self(out))
    }
    pub(crate) fn to_hex(self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}
impl Serialize for Sha256Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}
fn serialize_path<S: Serializer>(p: &RelativePath, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(p.as_str())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum EntryKind {
    Dir,
    File,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ManifestEntry {
    #[serde(serialize_with = "serialize_path")]
    pub(crate) path: RelativePath,
    pub(crate) kind: EntryKind,
    pub(crate) size: u64,
    pub(crate) sha256: Option<Sha256Digest>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ManifestStats {
    pub(crate) files: usize,
    pub(crate) dirs: usize,
    pub(crate) total_bytes: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Manifest(Vec<ManifestEntry>);
#[derive(Serialize, Deserialize)]
struct Body<T> {
    version: u32,
    entries: T,
}
impl Manifest {
    pub(crate) fn new(entries: Vec<ManifestEntry>) -> Res<Self> {
        validate_entries(&entries)?;
        Ok(Self(entries))
    }
    #[allow(dead_code)]
    pub(crate) fn validate(&self) -> Res<()> {
        Ok(())
    }
    pub(crate) fn entries(&self) -> &[ManifestEntry] {
        &self.0
    }
    pub(crate) fn root_name(&self) -> &str {
        self.0[0].path.root_name()
    }
    pub(crate) fn stats(&self) -> ManifestStats {
        let files = self.0.iter().filter(|e| e.kind == EntryKind::File).count();
        let total_bytes = self.0.iter().map(|e| e.size).sum();
        ManifestStats {
            files,
            dirs: self.0.len() - files,
            total_bytes,
        }
    }
    pub(crate) fn to_json_bytes(&self) -> Res<Vec<u8>> {
        let value = Body {
            version: MANIFEST_VERSION,
            entries: &self.0,
        };
        let mut buffer = vec![0u8; MAX_MANIFEST_BYTES];
        let written = {
            let mut writer = &mut buffer[..];
            serde_json::to_writer(&mut writer, &value).map_err(|_| err(Limit, "Manifest exceeds the size limit"))?;
            MAX_MANIFEST_BYTES - writer.len()
        };
        buffer.truncate(written);
        Ok(buffer)
    }
    pub(crate) fn from_json_bytes(input: &[u8]) -> Res<Self> {
        if input.len() > MAX_MANIFEST_BYTES {
            return Err(err(Limit, "Manifest exceeds the size limit"));
        }
        let raw: RawBody = serde_json::from_slice(input).map_err(|_| err(Protocol, "Bad JSON"))?;
        let Body {
            version,
            entries: raw_entries,
        } = raw;
        if raw_entries.len() > MAX_MANIFEST_ENTRIES {
            return Err(err(Limit, "Too many manifest entries"));
        }
        let payload = Body {
            version,
            entries: &raw_entries,
        };
        let canonical = serde_json::to_vec(&payload).map_err(|_| err(Protocol, "Bad JSON"))?;
        if canonical.as_slice() != input || version != MANIFEST_VERSION {
            return Err(err(Protocol, "Invalid manifest"));
        }
        let mut entries = Vec::with_capacity(raw_entries.len());
        for raw in raw_entries {
            let path = RelativePath::parse(raw.path)?;
            let sha256 = raw
                .sha256
                .map(|s| Sha256Digest::parse_lower_hex(&s).ok_or_else(|| err(Protocol, "Bad JSON")))
                .transpose()?;
            entries.push(ManifestEntry {
                path,
                kind: raw.kind,
                size: raw.size,
                sha256,
            });
        }
        Self::new(entries)
    }
    #[allow(dead_code)]
    pub(crate) fn digest(&self) -> Res<Sha256Digest> {
        Ok(Sha256Digest::of(&self.to_json_bytes()?))
    }
    #[allow(dead_code)]
    pub(crate) fn verify_digest(&self, expected: &Sha256Digest) -> Res<()> {
        (self.digest()? == *expected)
            .then_some(())
            .ok_or_else(digest_mismatch_error)
    }
    pub(crate) fn from_json_with_digest(input: &[u8], expected: &Sha256Digest) -> Res<Self> {
        if Sha256Digest::of(input) != *expected {
            return Err(digest_mismatch_error());
        }
        Self::from_json_bytes(input)
    }
}
fn validate_entries(entries: &[ManifestEntry]) -> Res<()> {
    match entries.len() {
        n if n < MIN_MANIFEST_ENTRIES => return Err(err(Protocol, "Invalid manifest")),
        n if n > MAX_MANIFEST_ENTRIES => return Err(err(Limit, "Too many manifest entries")),
        _ => {}
    }
    if entries.windows(2).any(|w| w[0].path.as_str() > w[1].path.as_str()) {
        return Err(err(Protocol, "Manifest entries are not sorted"));
    }
    let (mut total, mut seen) = (0u64, HashMap::new());
    for entry in entries {
        match entry.kind {
            EntryKind::Dir if entry.size == 0 && entry.sha256.is_none() => {}
            EntryKind::Dir => return Err(err(Protocol, "Invalid directory entry")),
            EntryKind::File if entry.sha256.is_none() => return Err(err(Protocol, "No sha256")),
            EntryKind::File => total = total.saturating_add(entry.size),
        }
        if total > MAX_TOTAL_BYTES || entry.size > MAX_FILE_BYTES {
            return Err(err(Limit, "Manifest exceeds byte limits"));
        }
        let key = entry.path.conflict_key();
        let parent = entry.path.parent();
        if let Some(parent) = parent {
            match key.rsplit_once('/').and_then(|(p, _)| seen.get(p)) {
                Some((stored, EntryKind::Dir)) if *stored == parent => {}
                None => return Err(err(Protocol, "Manifest parent is missing")),
                _ => return Err(err(Path, "Manifest path collision")),
            }
        }
        if seen.insert(key, (entry.path.as_str(), entry.kind)).is_some() {
            return Err(err(Path, "Manifest path collision"));
        }
        if parent.is_none() && entry.path.as_str() != entries[0].path.as_str() {
            return Err(err(Protocol, "Manifest entries must share one root"));
        }
    }
    Ok(())
}
#[derive(Serialize, Deserialize)]
struct RawEntry {
    path: String,
    kind: EntryKind,
    size: u64,
    sha256: Option<String>,
}
fn digest_mismatch_error() -> AppError {
    AppError::new(ErrorCode::Integrity, "Manifest digest mismatch").with_abort(AbortCode::Protocol)
}
