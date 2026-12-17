#![allow(dead_code, unused_imports)]
#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/process.rs"]
mod process;

use std::collections::HashSet;
use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::process::{Command, Output};

use tempfile::tempdir;

use fixtures::{expect_err, parse_phrase, private_dir, spawn_receiver, write_source};
use process::{BIN, WAIT, spawn_line, spawn_stdin, text};

const ROOM: &str = "00112233445566af";
const WORDS: &str = "abandon-abandon-abandon-abandon-abandon-abandon-abandon";

fn output_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().expect("run binary")
}

#[test]
fn help_version_and_usage_errors_are_stable() {
    let ok: &[(&[&str], Option<&str>)] = &[
        (&["--help"], None),
        (&["-h"], None),
        (&["send", "--help"], None),
        (&["receive", "--help"], None),
        (&["relay", "--help"], None),
        (&["--version"], Some("0.1.0")),
        (&["-V"], Some("0.1.0")),
        (&["send", "--version"], Some("0.1.0")),
        (&["receive", "--version"], Some("0.1.0")),
        (&["relay", "--version"], Some("0.1.0")),
    ];
    for &(args, version) in ok {
        let output = run(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        let stdout = output_text(&output.stdout);
        match version {
            Some(version) => assert!(stdout.contains(version)),
            None => assert!(!stdout.is_empty()),
        }
    }
    let dir = tempdir().expect("tempdir");
    let source = write_source(dir.path(), "src", b"usage");
    let s = source.to_str().unwrap();
    let peer = "1.1.1.1:1";
    let invalid: &[&[&str]] = &[
        &[],
        &["send"],
        &["send", s, "--listen", peer, "--relay", peer],
        &["send", s, "--listen", "example.com:7000", "-y"],
        &["receive", "extra"],
        &["receive", "--phrase-stdin"],
    ];
    for args in invalid {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
    let unknown = run(&["send", s, "--topsecretvalue", "-y"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(!output_text(&unknown.stderr).contains("topsecretvalue"));
    let no_yes = run(&["send", s]);
    assert_eq!(no_yes.status.code(), Some(2));
    assert!(output_text(&no_yes.stderr).contains("E_TTY"));
    assert!(no_yes.stdout.is_empty());
}

#[test]
fn phrase_validation_randomness_and_address_bounds_are_checked() {
    let dir = tempdir().expect("tempdir");
    let out = dir.path().join("out");
    private_dir(&out);
    let invalid = vec![
        "1-red-blue".to_owned(),
        format!("d/127.0.0.1:0/{ROOM}/{WORDS}"),
        format!("d/127.0.0.1:7447/{}/{}", ROOM.to_uppercase(), WORDS),
        format!("d/127.0.0.1:7447/{ROOM}/abandon"),
        format!("d/127.0.0.1:7447/{ROOM}/abandon-abandon-abandon-abandon-abandon-abandon-words"),
        format!("d/127.0.0.01:7447/{ROOM}/{WORDS}"),
        format!("d/127.0.0.1:65536/{ROOM}/{WORDS}"),
        format!("d/224.0.0.1:7447/{ROOM}/{WORDS}"),
        format!("d/255.255.255.255:7447/{ROOM}/{WORDS}"),
        format!("d/0.0.0.0:7447/{ROOM}/{WORDS}"),
        format!("d/example.com:7447/{ROOM}/{WORDS}"),
        format!("d/[::1]:7447/{ROOM}/{WORDS}"),
    ];
    let recv = |phrase: &str, tag: &str| spawn_receiver(dir.path(), &out, phrase, tag, false);
    for (index, phrase) in invalid.iter().enumerate() {
        let (mut child, stdout, stderr) = recv(phrase, &format!("invalid-{index}"));
        let err = expect_err(&mut child, &stderr, 2, "E_PHRASE");
        assert!(!err.contains(phrase));
        assert!(text(&stdout).is_empty());
    }

    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let refused_port = probe.local_addr().unwrap().port();
    drop(probe);
    let valid = format!("d/127.0.0.1:{refused_port}/{ROOM}/{WORDS}");
    let (mut child, stdout, stderr) = recv(&valid, "valid-refused");
    let _ = expect_err(&mut child, &stderr, 4, "E_NET");
    assert!(text(&stdout).is_empty());

    let list = bip39::Language::English.word_list();
    assert_eq!((list.len(), list[0], list[2047]), (2048, "abandon", "zoo"));
    let source = write_source(dir.path(), "tiny.bin", b"phrase");
    let mut unique = HashSet::new();
    for index in 0..100 {
        let mut cmd = Command::new(BIN);
        cmd.arg("send").arg(&source).arg("-y");
        let err_path = dir.path().join(format!("random-{index}.err"));
        let (mut child, line) = spawn_line(cmd, &err_path, WAIT);
        child.kill();
        assert!(unique.insert(line.clone()));
        let phrase = parse_phrase(&line);
        assert_eq!(phrase.mode, 'd');
        let words: Vec<&str> = phrase.password.split('-').collect();
        assert_eq!(words.len(), 7);
        assert!(words.iter().all(|word| list.contains(word)), "{words:?}");
    }
}

#[test]
fn source_errors_port_conflicts_and_quiet_behavior_are_reported() {
    let dir = tempdir().expect("tempdir");
    let missing = dir.path().join("missing");
    let output = run(&["send", missing.to_str().unwrap(), "-y"]);
    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty() && output_text(&output.stderr).contains("E_INPUT"));

    let bad_name_dir = dir.path().join("bad-source");
    private_dir(&bad_name_dir);
    #[cfg(windows)]
    let bad_name = "bad\u{202e}name";
    #[cfg(not(windows))]
    let bad_name = "bad<name";
    fs::write(bad_name_dir.join(bad_name), b"x").unwrap();
    let dangerous = run(&["send", bad_name_dir.to_str().unwrap(), "-y"]);
    assert_eq!(dangerous.status.code(), Some(7));
    assert!(dangerous.stdout.is_empty() && output_text(&dangerous.stderr).contains("E_PATH"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let linked = dir.path().join("linked");
        private_dir(&linked);
        symlink("missing", linked.join("link")).unwrap();
        let output = run(&["send", linked.to_str().unwrap(), "-y"]);
        assert_eq!(output.status.code(), Some(3));
        assert!(output.stdout.is_empty());
    }

    let source = write_source(dir.path(), "port.bin", b"port");
    let p = source.to_str().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let occupied = run(&["send", p, "--listen", &addr, "-y"]);
    assert_eq!(occupied.status.code(), Some(4));
    assert!(occupied.stdout.is_empty() && output_text(&occupied.stderr).contains("E_NET"));
    drop(listener);

    let quiet = write_source(dir.path(), "quiet.bin", &vec![7u8; 300_000]);
    let out = dir.path().join("quiet-out");
    private_dir(&out);
    let sender_err = dir.path().join("quiet-sender.err");
    let mut cmd = Command::new(BIN);
    cmd.arg("send").arg(&quiet).args(["-y", "--quiet"]);
    let (mut sender, phrase) = spawn_line(cmd, &sender_err, WAIT);
    let receiver_stdout = dir.path().join("quiet-recv.out");
    let receiver_err = dir.path().join("quiet-recv.err");
    let mut cmd = Command::new(BIN);
    cmd.arg("receive")
        .args(["--phrase-stdin", "-y", "--quiet"])
        .arg("-o")
        .arg(&out);
    let mut receiver = spawn_stdin(cmd, &receiver_stdout, &receiver_err, Some(&phrase));
    assert_eq!((receiver.wait_code(WAIT), sender.wait_code(WAIT)), (0, 0));
    let (sender_log, receiver_log) = (text(&sender_err), text(&receiver_err));
    assert!(sender_log.contains("Complete ") && receiver_log.contains("Complete "));
    assert!(!sender_log.contains("Progress ") && !receiver_log.contains("Progress "));
    assert!(text(&receiver_stdout).is_empty());
}
