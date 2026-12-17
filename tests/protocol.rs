#![allow(dead_code, unused_imports)]
#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/process.rs"]
mod process;
#[path = "common/proxy.rs"]
mod proxy;
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};
use {fixtures::*, process::*, proxy::*};
const HEADER_LEN: usize = 13;
const CHUNK: usize = 262_144;
const WORDS: &str = "abandon-abandon-abandon-abandon-abandon-abandon-abandon";
const ROOM_HEX: &str = "0011223344556677";
fn put(s: &mut TcpStream, bytes: &[u8], fragmented: bool) {
    if !fragmented {
        return s.write_all(bytes).unwrap();
    }
    for byte in bytes {
        s.write_all(&[*byte]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}
fn start_peer(mut s: TcpStream, role: Role, pw: &[u8], r: &[u8], frag: bool) -> TestPeer {
    let password = Password::new(pw);
    let a = Identity::new(b"phrase-ferry/1/send");
    let b = Identity::new(b"phrase-ferry/1/receive");
    let (state, msg) = if matches!(role, Role::Sender) {
        Spake2::<Ed25519Group>::start_a(&password, &a, &b)
    } else {
        Spake2::<Ed25519Group>::start_b(&password, &a, &b)
    };
    let own = msg.to_vec();
    put(&mut s, &own, frag);
    let mut peer = [0u8; PAKE_LEN];
    s.read_exact(&mut peer).unwrap();
    let shared = state.finish(&peer).unwrap();
    let (x, y) = if matches!(role, Role::Sender) {
        (&own[..], &peer[..])
    } else {
        (&peer[..], &own[..])
    };
    let mut input = b"PFV1".to_vec();
    input.extend_from_slice(&u16::try_from(r.len()).unwrap().to_be_bytes());
    input.extend_from_slice(r);
    input.extend_from_slice(x);
    input.extend_from_slice(y);
    let t: [u8; 32] = Sha256::digest(input).into();
    let h = Hkdf::<Sha256>::new(Some(&t), shared.as_ref());
    let mut keys = [[0u8; 32]; 2];
    h.expand(b"phrase-ferry/1/s2r", &mut keys[0]).unwrap();
    h.expand(b"phrase-ferry/1/r2s", &mut keys[1]).unwrap();
    TestPeer::new((s, role), (t, keys), (&own[..], peer))
}
fn socket(a: SocketAddrV4) -> TcpStream {
    let s = TcpStream::connect(SocketAddr::V4(a)).unwrap();
    s.set_nodelay(true).unwrap();
    s.set_read_timeout(Some(WAIT)).unwrap();
    s
}
fn connect_peer(p: &Phrase, frag: bool) -> TestPeer {
    let mut s = socket(p.addr);
    send_header(&mut s, b'R', &p.room);
    assert_eq!(read_status(&mut s), 2);
    start_peer(s, Role::Receiver, p.password.as_bytes(), p.route.as_bytes(), frag)
}
fn confirmed_peer(p: &Phrase) -> TestPeer {
    let mut peer = connect_peer(p, false);
    peer.send_confirm(false);
    peer.recv_confirm().unwrap();
    peer
}
fn want(i: u32, off: u64) -> Vec<u8> {
    let parts: [&[u8]; 3] = [&i.to_be_bytes(), &off.to_be_bytes(), &sha256(&[])];
    parts.concat()
}
fn recv_usable(p: &mut TestPeer) -> (u8, Vec<u8>) {
    loop {
        let (k, b) = p.recv().unwrap();
        if k != 0x04 {
            return (k, b);
        }
    }
}
fn offer(p: &mut TestPeer) -> (Vec<u8>, [u8; 32]) {
    let (k, h) = recv_usable(p);
    assert_eq!((k, h.len()), (0x10, 36));
    let (n, d) = (u32_at(&h, 0) as usize, hash_at(&h, 4));
    let mut m = Vec::with_capacity(n);
    while m.len() < n {
        let (k, b) = recv_usable(p);
        assert_eq!(k, 0x11);
        m.extend(b);
    }
    assert_eq!((m.len(), sha256(&m)), (n, d));
    (m, d)
}
fn send_offer_manifest(p: &mut TestPeer, m: &[u8], d: &[u8; 32]) {
    let mut h = u32::try_from(m.len()).unwrap().to_be_bytes().to_vec();
    h.extend_from_slice(d);
    p.send(0x10, &h);
    for chunk in m.chunks(CHUNK) {
        p.send(0x11, chunk);
    }
}
fn complete_single(p: &mut TestPeer) -> Vec<u8> {
    let (m, d) = offer(p);
    p.send(0x12, &d);
    p.send(0x20, &want(0, 0));
    let (k, start) = recv_usable(p);
    assert!(k == 0x21 && start == [0u8; 12]);
    let mut hash = Sha256::new();
    let mut off = 0u64;
    loop {
        let (k, b) = recv_usable(p);
        match k {
            0x22 => {
                assert_eq!((u32_at(&b, 0), u64_at(&b, 4)), (0, off));
                hash.update(&b[12..]);
                off += (b.len() - 12) as u64;
            }
            0x23 => {
                assert_eq!((b.len(), u32_at(&b, 0)), (36, 0));
                assert_eq!(&hash_at(&b, 4)[..], hash.finalize().as_slice());
                p.send(0x24, &b);
                break;
            }
            _ => panic!("unexpected frame"),
        }
    }
    let (k, f) = recv_usable(p);
    assert!(k == 0x30 && f == d);
    p.send(0x31, &d);
    m
}
type Fake = (Kid, TestPeer, PathBuf, PathBuf, PathBuf);
fn begin_fake(base: &Path, tag: &str) -> Fake {
    let out = base.join(format!("{tag}.out"));
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let a = match l.local_addr().unwrap() {
        SocketAddr::V4(a) => a,
        _ => panic!("expected IPv4"),
    };
    let phrase = format!("d/{a}/{ROOM_HEX}/{WORDS}");
    let room = parse_phrase(&phrase).room;
    let (kid, stdout, stderr) = spawn_receiver(base, &out, &phrase, tag, false);
    let (mut s, _) = l.accept().unwrap();
    s.set_read_timeout(Some(WAIT)).unwrap();
    let mut h = [0u8; HEADER_LEN];
    s.read_exact(&mut h).unwrap();
    assert_eq!(&h[..4], b"PFV1");
    assert_eq!((h[4], &h[5..]), (b'R', &room[..]));
    s.write_all(&[2]).unwrap();
    let route = format!("d/{a}/{ROOM_HEX}");
    let (pw, r) = (WORDS.as_bytes(), route.as_bytes());
    let mut peer = start_peer(s, Role::Sender, pw, r, false);
    peer.send_confirm(false);
    peer.recv_confirm().unwrap();
    (kid, peer, out, stdout, stderr)
}
fn bad_sender<F: FnOnce(&mut TestPeer)>(b: &Path, s: &Path, t: &str, c: i32, n: &str, a: F) {
    let mut sender = launch_send(b, s, None, t);
    let mut peer = confirmed_peer(&sender.phrase);
    a(&mut peer);
    let _ = expect_err(&mut sender.kid, &sender.err, c, n);
}
fn bad_receiver<F: FnOnce(&mut TestPeer)>(b: &Path, t: &str, c: i32, n: &str, a: F) {
    let (mut kid, mut peer, out, stdout, stderr) = begin_fake(b, t);
    a(&mut peer);
    let _ = expect_err(&mut kid, &stderr, c, n);
    assert!(text(&stdout).is_empty() && !out.join("demo").exists());
}
fn assert_absent(hay: &[u8], needle: &[u8]) {
    assert!(!hay.windows(needle.len()).any(|w| w == needle), "plaintext leaked");
}
fn assert_frames(mut b: &[u8]) {
    let mut first = true;
    while !b.is_empty() {
        assert!(b.len() >= 4);
        let n = u32_at(b, 0) as usize;
        assert!((17..=FRAME_MAX).contains(&n) && b.len() >= 4 + n);
        assert!(!first || n == 50);
        b = &b[4 + n..];
        first = false;
    }
    assert!(!first);
}
fn source(name: &str, data: &[u8]) -> (TempDir, PathBuf) {
    let dir = tempdir().unwrap();
    let path = write_source(dir.path(), name, data);
    (dir, path)
}
fn check_hidden(cs: &[&[u8]], s: &Sender, name: &str, marker: &[u8], manifest: &[u8]) {
    let secrets = [
        s.phrase.text.as_bytes(),
        s.phrase.password.as_bytes(),
        name.as_bytes(),
        marker,
        manifest,
    ];
    for chunk in cs {
        for secret in secrets {
            assert_absent(chunk, secret);
        }
    }
}
#[test]
fn authentication_fragmentation_and_malformed_frames_are_enforced() {
    let (d, src) = source("in.bin", b"auth");
    let mut s = launch_send(d.path(), &src, None, "tag");
    let mut p = connect_peer(&s.phrase, false);
    let mut w = p.build_wire(0x01, &p.confirm_body());
    *w.last_mut().unwrap() ^= 0x80;
    p.write_raw(&w);
    let err = expect_err(&mut s.kid, &s.err, 5, "E_AUTH");
    assert!(!err.contains("Send to the paired"));
    let mut s = launch_send(d.path(), &src, None, "reflect-confirm");
    let mut p = connect_peer(&s.phrase, false);
    let w = read_frame(&mut p.stream).unwrap();
    p.write_raw(&w);
    expect_err(&mut s.kid, &s.err, 5, "E_AUTH");
    bad_sender(d.path(), &src, "reflect-offer", 8, "E_INTEGRITY", |p| {
        let w = read_frame(&mut p.stream).unwrap();
        p.write_raw(&w);
    });
    let mut first = launch_send(d.path(), &src, None, "first");
    let mut p = connect_peer(&first.phrase, true);
    let old = p.send_confirm(true);
    p.recv_confirm().unwrap();
    let (share, transcript, key) = (p.share, p.transcript, p.s2r);
    p.send(0x02, &[]);
    expect_err(&mut first.kid, &first.err, 6, "E_DECLINED");
    let mut second = launch_send(d.path(), &src, None, "second");
    let mut p = connect_peer(&second.phrase, false);
    assert_ne!(share, p.share);
    assert_ne!(transcript, p.transcript);
    assert_ne!(key, p.s2r);
    p.write_raw(&old);
    expect_err(&mut second.kid, &second.err, 5, "E_AUTH");
    bad_sender(d.path(), &src, "dup-confirm", 8, "E_PROTOCOL", |p| {
        let b = p.confirm_body();
        p.send(0x01, &b);
    });
    bad_sender(d.path(), &src, "out-of-order", 8, "E_PROTOCOL", |p| {
        p.send(0x20, &want(0, 0));
    });
    bad_sender(d.path(), &src, "wrong-accept", 8, "E_INTEGRITY", |p| {
        let (_, mut d) = offer(p);
        d[0] ^= 1;
        p.send(0x12, &d);
    });
    bad_sender(d.path(), &src, "bad-offset", 8, "E_PROTOCOL", |p| {
        let (_, d) = offer(p);
        p.send(0x12, &d);
        p.send(0x20, &want(0, u64::MAX));
    });
}
#[test]
fn receiver_rejects_bad_manifests_content_and_frames() {
    let d = tempdir().unwrap();
    bad_receiver(d.path(), "bad-manifest", 8, "E_INTEGRITY", |p| {
        let m = file_manifest("demo", b"good");
        let mut digest = sha256(&m);
        digest[0] ^= 1;
        send_offer_manifest(p, &m, &digest);
    });
    bad_receiver(d.path(), "bad-content", 8, "E_INTEGRITY", |p| {
        let (good, bad) = (b"GOOD-DATA-1234", b"BAD!-DATA-5678");
        let m = file_manifest("demo", good);
        let digest = sha256(&m);
        send_offer_manifest(p, &m, &digest);
        let (k, a) = recv_usable(p);
        assert_eq!((k, a.as_slice()), (0x12, &digest[..]));
        let (k, w) = recv_usable(p);
        assert_eq!(k, 0x20);
        let start = &w[..12];
        p.send(0x21, start);
        p.send(0x22, &[start, &bad[..]].concat());
        p.send(0x23, &[&w[..4], &sha256(good)].concat());
    });
    bad_receiver(d.path(), "truncated", 4, "E_NET", |p| {
        let m = file_manifest("demo", b"hello");
        let mut h = u32::try_from(m.len()).unwrap().to_be_bytes().to_vec();
        h.extend_from_slice(&sha256(&m));
        p.send(0x10, &h);
        let partial = [0, 0, 0, 100, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        p.stream.write_all(&partial).unwrap();
        p.stream.shutdown(Shutdown::Write).unwrap();
    });
    bad_receiver(d.path(), "oversized", 8, "E_PROTOCOL", |p| {
        let too = (FRAME_MAX as u32 + 1).to_be_bytes();
        p.stream.write_all(&too).unwrap();
    });
}
#[test]
fn pairing_headers_and_relay_limits_use_fixed_statuses() {
    let (d, src) = source("in.bin", b"headers");
    let mut sender = launch_send(d.path(), &src, None, "bad-direct");
    let mut raw = socket(sender.phrase.addr);
    raw.write_all(&[b'X'; HEADER_LEN]).unwrap();
    let mut one = [0u8; 1];
    assert_eq!((read_status(&mut raw), raw.read(&mut one).unwrap()), (5, 0));
    expect_err(&mut sender.kid, &sender.err, 8, "E_PROTOCOL");
    let mut relay = spawn_relay(d.path(), "headers-relay");
    let mut raw = socket(relay.addr);
    raw.write_all(&[b'Y'; HEADER_LEN]).unwrap();
    assert_eq!((read_status(&mut raw), raw.read(&mut one).unwrap()), (5, 0));
    let mut raw = socket(relay.addr);
    send_header(&mut raw, b'R', &[0xab; 8]);
    assert_eq!((read_status(&mut raw), raw.read(&mut one).unwrap()), (3, 0));
    let mut held = Vec::new();
    for i in 0..16u8 {
        let mut s = socket(relay.addr);
        send_header(&mut s, b'S', &[i; 8]);
        assert_eq!(read_status(&mut s), 1);
        held.push(s);
    }
    for room in [[99u8; 8], [0; 8]] {
        let mut s = socket(relay.addr);
        send_header(&mut s, b'S', &room);
        assert_eq!(read_status(&mut s), 4);
    }
    assert!(relay.kid.running());
}
#[test]
fn recorded_streams_hide_plaintext_direct_and_relay() {
    let name = "PF_FILE_MARKER_d7b2.txt";
    let marker = b"PF_BODY_MARKER_c4f8a1_9e20";
    let mut body = marker.to_vec();
    body.resize(4096, b'.');
    let (d, src) = source(name, &body);
    let manifest = file_manifest(name, &body);
    let mut sender = launch_send(d.path(), &src, None, "direct-record");
    let mut p = confirmed_peer(&sender.phrase);
    assert_eq!(complete_single(&mut p), manifest);
    assert_eq!(sender.kid.wait_code(WAIT), 0);
    let chunks = [&p.incoming[..], &p.outgoing[..]];
    check_hidden(&chunks, &sender, name, marker, &manifest);
    assert_frames(&p.incoming[PAKE_LEN..]);
    assert_frames(&p.outgoing[PAKE_LEN..]);
    assert!(!text(&sender.err).contains(&sender.phrase.text));
    assert!(!text(&sender.err).contains(&sender.phrase.password));
    let relay = spawn_relay(d.path(), "capture-relay");
    let capture = start_capture(relay.addr);
    let mut sender = launch_send(d.path(), &src, Some(capture.0), "relay-send");
    let out = d.path().join("relay-out");
    let phrase = &sender.phrase.text;
    let (mut rec, rout, rerr) = spawn_receiver(d.path(), &out, phrase, "relay-recv", false);
    assert_eq!(rec.wait_code(WAIT), 0);
    assert_eq!(sender.kid.wait_code(WAIT), 0);
    let recs = capture.finish();
    assert_eq!(recs.len(), 2);
    assert_eq!(&recs[0].c2s[..4], b"PFV1");
    assert_eq!(recs[0].c2s[4], b'S');
    assert_eq!(&recs[1].c2s[..4], b"PFV1");
    assert_eq!(recs[1].c2s[4], b'R');
    assert_eq!((recs[0].s2c[0], recs[0].s2c[1], recs[1].s2c[0]), (1, 2, 2));
    assert_frames(&recs[0].c2s[HEADER_LEN + PAKE_LEN..]);
    assert_frames(&recs[1].c2s[HEADER_LEN + PAKE_LEN..]);
    assert_frames(&recs[0].s2c[2 + PAKE_LEN..]);
    assert_frames(&recs[1].s2c[1 + PAKE_LEN..]);
    let chunks = [&recs[0].c2s[..], &recs[0].s2c[..]];
    check_hidden(&chunks, &sender, name, marker, &manifest);
    let chunks = [&recs[1].c2s[..], &recs[1].s2c[..]];
    check_hidden(&chunks, &sender, name, marker, &manifest);
    for log in [text(&relay.err), text(&sender.err), text(&rerr)] {
        assert!(!log.contains(&sender.phrase.text));
        assert!(!log.contains(&sender.phrase.password));
    }
    assert!(text(&rout).is_empty());
    assert_eq!(fs::read(out.join(name)).unwrap(), body);
    assert_eq!(fs::read_dir(&relay.work).unwrap().count(), 0);
}
#[test]
fn lost_committed_receipt_is_unconfirmed_but_committed() {
    let data = vec![0x3cu8; 4096];
    let (d, src) = source("receipt.bin", &data);
    let relay = spawn_relay(d.path(), "receipt-relay");
    let proxy = start_drop_receipt(relay.addr);
    let mut sender = launch_send(d.path(), &src, Some(proxy), "loss-send");
    let out = d.path().join("loss-out");
    let phrase = &sender.phrase.text;
    let (mut rec, rout, rerr) = spawn_receiver(d.path(), &out, phrase, "loss-recv", false);
    assert_eq!(rec.wait_code(WAIT), 0);
    expect_err(&mut sender.kid, &sender.err, 4, "E_UNCONFIRMED");
    assert!(text(&rerr).contains("Complete files=1 dirs=0") && text(&rout).is_empty());
    assert_eq!(fs::read(out.join("receipt.bin")).unwrap(), data);
}
