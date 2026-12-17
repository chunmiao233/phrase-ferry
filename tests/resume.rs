#![allow(dead_code, unused_imports)]

#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/process.rs"]
mod process;
#[path = "common/proxy.rs"]
mod proxy;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tempfile::tempdir;

use fixtures::{expect_err, hex, launch_send, private_dir, spawn_receiver, spawn_relay};
use process::{WAIT, text};
use proxy::{start_capture, start_cut};

const CHUNK: u64 = 262_144;

fn find_stage(dir: &Path) -> PathBuf {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with(".phrase-ferry-") && name.ends_with(".part")
        })
        .expect("staged batch")
}

fn field(line: &str, name: &str) -> u64 {
    let value = line
        .split_whitespace()
        .find_map(|part| part.strip_prefix(name))
        .expect(name);
    value.parse().expect(name)
}

#[test]
fn interrupted_transfer_resumes_only_with_matching_prefix() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("root");
    private_dir(&source);
    let blob = source.join("blob.bin");
    let block = vec![0x5au8; 1024 * 1024];
    let mut file = File::create(&blob).unwrap();
    let mut expected_hash = Sha256::new();
    for _ in 0..64 {
        file.write_all(&block).unwrap();
        expected_hash.update(&block);
    }
    file.sync_all().unwrap();
    drop(file);
    let expected = hex(&expected_hash.finalize());
    let total = 64 * 1024 * 1024u64;
    let receive =
        |out: &Path, phrase: &str, tag: &str, resume: bool| spawn_receiver(dir.path(), out, phrase, tag, resume);

    let mut relay = spawn_relay(dir.path(), "resume-relay");
    let relay_addr = relay.addr;
    let cut = start_cut(relay_addr, 2_000_000);
    let mut interrupted = launch_send(dir.path(), &source, Some(cut), "resume-cut-send");
    let out = dir.path().join("resume-out");
    private_dir(&out);
    let (mut cut_recv, _, _) = receive(&out, &interrupted.phrase.text, "resume-cut-recv", false);
    assert!(cut_recv.wait_code(WAIT) != 0 && interrupted.kid.wait_code(WAIT) != 0);
    assert!(!out.join("root").exists());

    let stage = find_stage(&out);
    let staged = stage.join("payload").join("blob.bin");
    let partial = fs::metadata(&staged).expect("staged file").len();
    assert!(partial > 0 && partial < total);
    let resumed = (partial / CHUNK) * CHUNK;
    assert!(resumed > 0);

    let mut no_resume_send = launch_send(dir.path(), &source, Some(relay_addr), "no-resume-send");
    let (mut no_resume_recv, no_stdout, no_err) = receive(&out, &no_resume_send.phrase.text, "no-resume-recv", false);
    let _ = expect_err(&mut no_resume_recv, &no_err, 7, "E_PARTIAL");
    assert_eq!(no_resume_send.kid.wait_code(WAIT), 7);
    assert!(text(&no_stdout).is_empty());
    assert!(!out.join("root").exists());
    assert_eq!(fs::metadata(&staged).unwrap().len(), partial);

    let capture = start_capture(relay_addr);
    let mut resume_send = launch_send(dir.path(), &source, Some(capture.0), "resume-send");
    let (mut resume_recv, resume_stdout, resume_err) = receive(&out, &resume_send.phrase.text, "resume-recv", true);
    assert_eq!(resume_recv.wait_code(WAIT), 0);
    assert_eq!(resume_send.kid.wait_code(WAIT), 0);
    let recs = capture.finish();
    assert!(text(&resume_stdout).is_empty());

    let receiver_log = text(&resume_err);
    let sender_log = text(&resume_send.err);
    let complete = receiver_log
        .lines()
        .find(|line| line.starts_with("Complete "))
        .expect("Complete line");
    assert_eq!(field(complete, "resumed="), resumed);
    assert_eq!(field(complete, "transferred="), total - resumed);
    assert!(sender_log.contains(&format!("resumed={resumed}")));
    assert!(sender_log.contains(&format!("transferred={}", total - resumed)));
    assert!(recs[0].c2s.len() as u64 <= total - resumed + 200_000);

    let final_path = out.join("root").join("blob.bin");
    let mut committed = File::open(&final_path).expect("final file");
    let mut actual_hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let count = committed.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        actual_hash.update(&buffer[..count]);
    }
    assert_eq!(hex(&actual_hash.finalize()), expected);
    assert_eq!(fs::metadata(&final_path).unwrap().len(), total);
    assert!(fs::read_dir(&out).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".phrase-ferry-")
    }));
    relay.kid.kill();
}
