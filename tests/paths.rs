#![allow(dead_code, unused_imports)]
#[path = "../src/error.rs"]
mod error;
#[path = "../src/fsutil.rs"]
mod fsutil;
#[path = "../src/limits.rs"]
mod limits;
#[path = "../src/manifest.rs"]
mod manifest;
#[path = "../src/path.rs"]
mod path;
#[path = "../src/staging.rs"]
mod staging;
#[path = "../src/sys/mod.rs"]
mod sys;
use fsutil::{ExpectedNode, OutputDirectory, StagedBatch, TreeKind};
use limits::{
    MAX_FILE_BYTES, MAX_MANIFEST_BYTES, MAX_MANIFEST_ENTRIES, MAX_PATH_COMPONENT_BYTES, MAX_PATH_DEPTH,
    MAX_RELATIVE_PATH_BYTES, MAX_TOTAL_BYTES,
};
use manifest::{EntryKind, Manifest, ManifestEntry, Sha256Digest};
use path::RelativePath;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
fn entry(raw: &str, kind: EntryKind, size: u64, hash: Option<Sha256Digest>) -> ManifestEntry {
    let path = RelativePath::parse(raw.to_owned()).unwrap();
    ManifestEntry {
        path,
        kind,
        size,
        sha256: hash,
    }
}
fn d(raw: &str) -> ManifestEntry {
    entry(raw, EntryKind::Dir, 0, None)
}
fn f(raw: &str, size: u64) -> ManifestEntry {
    entry(raw, EntryKind::File, size, Some(Sha256Digest::of(&[])))
}
fn man(entries: Vec<ManifestEntry>) -> Vec<u8> {
    Manifest::new(entries).unwrap().to_json_bytes().unwrap()
}
fn dirs(count: usize) -> Vec<ManifestEntry> {
    let mut entries = vec![d("root")];
    for index in 1..count {
        entries.push(d(&format!("root/{index:05}")));
    }
    entries
}
fn node(raw: &str, kind: TreeKind, size: u64) -> ExpectedNode {
    ExpectedNode {
        path: RelativePath::parse(raw.to_owned()).unwrap(),
        kind,
        size,
    }
}
#[cfg(unix)]
fn private_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    private_mode(path, 0o700);
}
fn private_file(path: &Path, data: &[u8]) -> File {
    let mut options = OpenOptions::new();
    options.create_new(true).read(true).write(true);
    let mut file = options.open(path).unwrap();
    #[cfg(unix)]
    private_mode(path, 0o600);
    file.write_all(data).unwrap();
    file.flush().unwrap();
    file
}
fn trusted_output() -> (TempDir, PathBuf, OutputDirectory) {
    let root = tempfile::tempdir().unwrap();
    private_dir(root.path());
    let out = root.path().join("out");
    private_dir(&out);
    let output = OutputDirectory::resolve(&out).unwrap();
    (root, out, output)
}
fn stage_name(bytes: &[u8]) -> String {
    format!(".phrase-ferry-{}.part", Sha256Digest::of(bytes).to_hex())
}
type Prepared = (Vec<u8>, PathBuf, StagedBatch);
fn prepare(output: &OutputDirectory, out: &Path, entries: Vec<ManifestEntry>) -> Prepared {
    let bytes = man(entries);
    let batch = StagedBatch::create_new(output, &bytes).unwrap();
    let stage = out.join(stage_name(&bytes));
    private_dir(&stage.join("payload"));
    (bytes, stage, batch)
}
#[test]
fn relative_paths_manifest_limits_and_json_are_strict() {
    assert!(RelativePath::parse("demo/空目录/file.txt".into()).is_ok());
    for raw in [
        "",
        ".",
        "..",
        "/abs",
        "a/../b",
        "a//b",
        "a\\b",
        "C:/windows",
        "//server/share",
        "trailing ",
        "trailing.",
        "CON",
        "con.txt",
        "NUL",
        "COM1",
        "LPT9",
        "COM¹",
        ".phrase-ferry-root",
    ] {
        assert!(RelativePath::parse(raw.into()).is_err(), "{raw:?}");
    }
    for symbol in ['<', '>', ':', '"', '|', '?', '*', '\t', '\u{202e}'] {
        assert!(RelativePath::parse(format!("bad{symbol}name")).is_err());
    }
    let depth = vec!["a"; MAX_PATH_DEPTH].join("/");
    assert!(RelativePath::parse(depth).is_ok());
    let over_depth = vec!["a"; MAX_PATH_DEPTH + 1].join("/");
    assert!(RelativePath::parse(over_depth).is_err());
    let component = "a".repeat(MAX_PATH_COMPONENT_BYTES);
    assert!(RelativePath::parse(component).is_ok());
    let over_component = "a".repeat(MAX_PATH_COMPONENT_BYTES + 1);
    assert!(RelativePath::parse(over_component).is_err());
    let path_at = vec!["a".repeat(204); 5].join("/");
    assert_eq!(path_at.len(), MAX_RELATIVE_PATH_BYTES);
    let over_path = format!("a{path_at}");
    assert_eq!(over_path.len(), MAX_RELATIVE_PATH_BYTES + 1);
    assert!(RelativePath::parse(path_at).is_ok());
    assert!(RelativePath::parse(over_path).is_err());
    assert!(Manifest::new(vec![d("root"), d("root/a"), f("root/a/b", 0)]).is_ok());
    assert!(Manifest::new(vec![d("root"), d("root/a"), d("root/a")]).is_err());
    assert!(Manifest::new(vec![d("root"), f("root/a", 0), f("root/a/b", 0)]).is_err());
    assert!(Manifest::new(vec![d("root"), f("root/a/b", 0)]).is_err());
    assert!(Manifest::new(vec![d("root"), d("root/b"), d("root/a")]).is_err());
    assert!(Manifest::new(vec![d("Demo"), f("Demo/A", 0), f("Demo/a", 0)]).is_err());
    let decomposed = RelativePath::parse("Demo/cafe\u{301}".into()).unwrap();
    let composed = RelativePath::parse("Demo/café".into()).unwrap();
    assert_eq!(decomposed.conflict_key(), composed.conflict_key());
    assert!(Manifest::new(vec![d("Demo"), f("Demo/cafe\u{301}", 0), f("Demo/café", 0)]).is_err());
    assert!(Manifest::new(vec![f("root", MAX_FILE_BYTES)]).is_ok());
    assert!(Manifest::new(vec![f("root", MAX_FILE_BYTES + 1)]).is_err());
    let half = MAX_TOTAL_BYTES / 2;
    assert!(Manifest::new(vec![d("root"), f("root/a", half), f("root/b", half)]).is_ok());
    assert!(Manifest::new(vec![d("root"), f("root/a", half), f("root/b", half + 1)]).is_err());
    assert!(Manifest::new(dirs(MAX_MANIFEST_ENTRIES)).is_ok());
    assert!(Manifest::new(dirs(MAX_MANIFEST_ENTRIES + 1)).is_err());
    assert!(Manifest::from_json_bytes(&vec![b'{'; MAX_MANIFEST_BYTES + 1]).is_err());
    let bytes = man(vec![d("demo")]);
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert_eq!(
        Manifest::from_json_bytes(&bytes).unwrap().to_json_bytes().unwrap(),
        bytes
    );
    let malformed = [
        format!("{text}\n"),
        text.replace("\"version\":1", "\"version\": 1"),
        text.replace("\"version\":1,", "\"version\":1,\"extra\":0,"),
        text.replace(",\"sha256\":null", ""),
    ];
    for raw in malformed {
        assert!(Manifest::from_json_bytes(raw.as_bytes()).is_err());
    }
    let mut bom = vec![0xef, 0xbb, 0xbf];
    bom.extend_from_slice(text.as_bytes());
    assert!(Manifest::from_json_bytes(&bom).is_err());
}
#[test]
fn staging_resume_commit_and_noreplace_are_safe() {
    let (_root, out, output) = trusted_output();
    fs::write(out.join("file"), b"old").unwrap();
    private_dir(&out.join("dir"));
    assert!(output.ensure_final_absent("file").is_err());
    assert!(output.ensure_final_absent("dir").is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing", out.join("dangling")).unwrap();
        assert!(output.ensure_final_absent("dangling").is_err());
    }
    assert!(OutputDirectory::resolve(&out.join("file")).is_err());
    let bytes = man(vec![d("demo")]);
    private_dir(&out.join(stage_name(&bytes)));
    assert!(output.ensure_stage_available(&bytes).is_err());
    let (_root2, out2, output2) = trusted_output();
    let entries = vec![d("demo"), f("demo/data.bin", 10)];
    let (batch_bytes, stage2, batch) = prepare(&output2, &out2, entries);
    let data_path = stage2.join("payload/data.bin");
    drop(private_file(&data_path, b"1234"));
    let expected = vec![
        node("demo", TreeKind::Directory, 0),
        node("demo/data.bin", TreeKind::File, 10),
    ];
    let view = batch.verify_resume_tree(&expected).unwrap();
    let relative = RelativePath::parse("demo/data.bin".into()).unwrap();
    assert_eq!(view.staged_file_size(&relative), Some(4));
    OpenOptions::new()
        .write(true)
        .open(&data_path)
        .unwrap()
        .set_len(11)
        .unwrap();
    assert!(batch.verify_resume_tree(&expected).is_err());
    OpenOptions::new()
        .write(true)
        .open(&data_path)
        .unwrap()
        .set_len(10)
        .unwrap();
    assert!(batch.verify_finished_tree(&expected).is_ok());
    assert!(StagedBatch::open_resume(&output2, &batch_bytes).is_err());
    drop(batch);
    #[cfg(unix)]
    {
        fs::hard_link(stage2.join("manifest.json"), out2.join("manifest-alias")).unwrap();
        assert!(StagedBatch::open_resume(&output2, &batch_bytes).is_err());
        fs::remove_file(out2.join("manifest-alias")).unwrap();
    }
    drop(StagedBatch::open_resume(&output2, &batch_bytes).unwrap());
    assert!(StagedBatch::open_resume(&output2, man(vec![d("other")])).is_err());
    let (_root3, out3, output3) = trusted_output();
    let (_, stage3, batch3) = prepare(&output3, &out3, vec![d("demo")]);
    let relative = RelativePath::parse("demo/data.bin".into()).unwrap();
    let mut staged = batch3.open_or_create_file(&relative, 5).unwrap();
    assert!(!staged.was_existing());
    staged.write_at(0, b"abc").unwrap();
    staged.truncate_to_prefix(1).unwrap();
    staged.write_at(1, b"Z").unwrap();
    assert!(staged.write_at(0, b"x").is_err());
    staged.write_at(2, b"cd").unwrap();
    staged.sync_all().unwrap();
    drop(staged);
    assert_eq!(fs::read(stage3.join("payload/data.bin")).unwrap(), b"aZcd");
    for existing in [true, false] {
        let (_root, out, output) = trusted_output();
        fs::write(out.join("sentinel"), b"keep").unwrap();
        let (_, stage, batch) = prepare(&output, &out, vec![d("demo")]);
        if existing {
            private_dir(&out.join("demo"));
            fs::write(out.join("demo/old"), b"old").unwrap();
        }
        match batch.commit("demo") {
            Ok(outcome) => assert!(!existing && !outcome.cleanup_warning),
            Err(_) => assert!(existing),
        }
        assert!(out.join("demo").is_dir());
        assert!(stage.is_dir() == existing && stage.exists() == existing);
        let old = fs::read(out.join("demo/old")).unwrap_or_default();
        assert_eq!(old, if existing { b"old".to_vec() } else { Vec::new() });
        assert_eq!(fs::read(out.join("sentinel")).unwrap(), b"keep");
    }
    let (_root6, out6, _output) = trusted_output();
    let (source, destination) = (out6.join("source"), out6.join("destination"));
    drop(private_file(&source, b"source"));
    drop(private_file(&destination, b"destination"));
    assert!(sys::rename_noreplace(&source, &destination).is_err());
    assert_eq!(fs::read(&source).unwrap(), b"source");
    assert_eq!(fs::read(&destination).unwrap(), b"destination");
}
