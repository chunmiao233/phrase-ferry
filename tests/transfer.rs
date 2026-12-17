#![allow(dead_code, unused_imports)]

#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/process.rs"]
mod process;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use tempfile::tempdir;
use walkdir::WalkDir;

use fixtures::{expect_err, launch_send, private_dir, spawn_receiver, spawn_relay, write_source, wrong_phrase};
use process::{WAIT, text};

fn fill(path: &Path, size: usize, seed: u8) {
    let data: Vec<u8> = (0..size).map(|i| (i as u8).wrapping_add(seed)).collect();
    fs::write(path, data).unwrap();
}

fn tree(root: &Path) -> Vec<(String, bool, Vec<u8>)> {
    let mut items: Vec<_> = WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let rel = entry.path().strip_prefix(root).unwrap().to_string_lossy().into_owned();
            let directory = entry.file_type().is_dir();
            let bytes = if directory {
                Vec::new()
            } else {
                fs::read(entry.path()).unwrap()
            };
            (rel, directory, bytes)
        })
        .collect();
    items.sort_by(|left, right| left.0.cmp(&right.0));
    items
}

fn complete_sha(stderr: &str) -> &str {
    let line = stderr
        .lines()
        .find(|line| line.starts_with("Complete "))
        .expect("Complete line");
    line.split("sha256=").nth(1).expect("sha256").trim()
}

fn assert_no_stage(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".phrase-ferry-"), "stale stage {name}");
    }
}

fn make_tree(base: &Path) -> PathBuf {
    let source = base.join("source");
    fs::create_dir_all(source.join("空目录")).unwrap();
    fs::create_dir_all(source.join("sub dir")).unwrap();
    fs::create_dir_all(source.join("empty-parent")).unwrap();
    fs::write(source.join("说明.md"), b"hello unicode").unwrap();
    fs::write(source.join("zero"), b"").unwrap();
    fs::write(source.join(".hidden"), b"hidden").unwrap();
    fill(&source.join("sub dir/random.bin"), 1024 * 1024, 3);
    fill(&source.join("sub dir/f262143"), 262_143, 5);
    fill(&source.join("sub dir/f262144"), 262_144, 7);
    fill(&source.join("sub dir/f262145"), 262_145, 9);
    source
}

#[test]
fn direct_transfer_matches_tree_and_digest() {
    let dir = tempdir().unwrap();
    let source = make_tree(dir.path());
    let out = dir.path().join("direct");
    private_dir(&out);
    let mut sender = launch_send(dir.path(), &source, None, "direct-send");
    assert_eq!(sender.phrase.mode, 'd');
    let receive = |out: &Path, phrase: &str, tag: &str| spawn_receiver(dir.path(), out, phrase, tag, false);
    let (mut receiver, receiver_stdout, receiver_err) = receive(&out, &sender.phrase.text, "direct-recv");
    assert_eq!((receiver.wait_code(WAIT), sender.kid.wait_code(WAIT)), (0, 0));
    assert_eq!(tree(&source), tree(&out.join("source")));
    assert_no_stage(&out);
    assert!(text(&receiver_stdout).is_empty());
    let (sender_log, receiver_log) = (text(&sender.err), text(&receiver_err));
    assert!(sender_log.contains("Complete files=") && receiver_log.contains("Complete files="));
    assert_eq!(complete_sha(&sender_log), complete_sha(&receiver_log));
    assert!(!sender_log.contains(&sender.phrase.text));
    assert!(!sender_log.contains(&sender.phrase.password));
}

#[test]
fn source_change_after_scan_and_existing_destination_fail() {
    let dir = tempdir().unwrap();
    let receive = |out: &Path, phrase: &str, tag: &str| spawn_receiver(dir.path(), out, phrase, tag, false);
    let source = write_source(dir.path(), "change.bin", &vec![1u8; 512 * 1024]);
    let out = dir.path().join("change-out");
    private_dir(&out);
    let mut sender = launch_send(dir.path(), &source, None, "change-send");
    let mut changed = OpenOptions::new().append(true).open(&source).unwrap();
    changed.write_all(b"changed").unwrap();
    changed.sync_all().unwrap();
    drop(changed);
    let (mut receiver, receiver_stdout, _) = receive(&out, &sender.phrase.text, "change-recv");
    let _ = expect_err(&mut sender.kid, &sender.err, 3, "E_CHANGED");
    assert_ne!(receiver.wait_code(WAIT), 0);
    assert!(!out.join("change.bin").exists());
    assert!(text(&receiver_stdout).is_empty());

    let existing_source = write_source(dir.path(), "note.txt", b"new contents");
    let existing_out = dir.path().join("existing-out");
    private_dir(&existing_out);
    fs::write(existing_out.join("note.txt"), b"old contents").unwrap();
    fs::write(existing_out.join("sentinel"), b"keep").unwrap();
    let mut sender = launch_send(dir.path(), &existing_source, None, "exists-send");
    let (mut receiver, _, receiver_err) = receive(&existing_out, &sender.phrase.text, "exists-recv");
    let _ = expect_err(&mut receiver, &receiver_err, 7, "E_EXISTS");
    assert_eq!(sender.kid.wait_code(WAIT), 7);
    assert_eq!(fs::read(existing_out.join("note.txt")).unwrap(), b"old contents");
    assert_eq!(fs::read(existing_out.join("sentinel")).unwrap(), b"keep");
}

#[test]
fn relay_reuses_concurrently_and_rejects_wrong_word() {
    let dir = tempdir().unwrap();
    let receive = |out: &Path, phrase: &str, tag: &str| spawn_receiver(dir.path(), out, phrase, tag, false);
    let mut relay = spawn_relay(dir.path(), "transfer-relay");

    let first_source = write_source(dir.path(), "first.bin", b"first data");
    let first_out = dir.path().join("first-out");
    private_dir(&first_out);
    let mut sender_a = launch_send(dir.path(), &first_source, Some(relay.addr), "relay-first");
    assert_eq!(sender_a.phrase.mode, 'r');
    let (mut recv_a, out_a, err_a) = receive(&first_out, &sender_a.phrase.text, "relay-first-recv");
    assert_eq!((recv_a.wait_code(WAIT), sender_a.kid.wait_code(WAIT)), (0, 0));
    assert_eq!(fs::read(first_out.join("first.bin")).unwrap(), b"first data");
    assert!(text(&out_a).is_empty());
    assert!(!text(&err_a).contains(&sender_a.phrase.text));

    let source_b = write_source(dir.path(), "alpha.bin", b"alpha payload");
    let source_c = write_source(dir.path(), "beta.bin", b"beta payload!");
    let mut sender_b = launch_send(dir.path(), &source_b, Some(relay.addr), "relay-b");
    let mut sender_c = launch_send(dir.path(), &source_c, Some(relay.addr), "relay-c");
    let out_b = dir.path().join("out-b");
    let out_c = dir.path().join("out-c");
    private_dir(&out_b);
    private_dir(&out_c);
    let (mut recv_b, _, _) = receive(&out_b, &sender_b.phrase.text, "recv-b");
    let (mut recv_c, _, _) = receive(&out_c, &sender_c.phrase.text, "recv-c");
    assert_eq!(recv_b.wait_code(WAIT), 0);
    assert_eq!(recv_c.wait_code(WAIT), 0);
    assert_eq!(sender_b.kid.wait_code(WAIT), 0);
    assert_eq!(sender_c.kid.wait_code(WAIT), 0);
    assert_eq!(fs::read(out_b.join("alpha.bin")).unwrap(), b"alpha payload");
    assert_eq!(fs::read(out_c.join("beta.bin")).unwrap(), b"beta payload!");

    let wrong_source = write_source(dir.path(), "wrong.bin", b"secret");
    let mut sender_d = launch_send(dir.path(), &wrong_source, Some(relay.addr), "relay-wrong");
    let bad_phrase = wrong_phrase(&sender_d.phrase);
    let wrong_out = dir.path().join("wrong-out");
    private_dir(&wrong_out);
    let (mut receiver_d, stdout_d, stderr_d) = receive(&wrong_out, &bad_phrase, "wrong-recv");
    let _ = expect_err(&mut sender_d.kid, &sender_d.err, 5, "E_AUTH");
    let _ = expect_err(&mut receiver_d, &stderr_d, 5, "E_AUTH");
    assert!(text(&stdout_d).is_empty());
    assert!(!wrong_out.join("wrong.bin").exists());
    assert!(relay.kid.running());
    relay.kid.kill();
}
