#![allow(dead_code, unused_imports)]
use super::process::{BIN, Kid, WAIT, read_frame, spawn_line, spawn_stdin, text};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddrV4, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
pub fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
pub fn write_source(base: &Path, name: &str, data: &[u8]) -> PathBuf {
    let path = base.join(name);
    fs::write(&path, data).expect("write source");
    path
}
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn decode_room(text: &str) -> [u8; 8] {
    assert_eq!(text.len(), 16);
    std::array::from_fn(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
}
#[derive(Clone)]
pub struct Phrase {
    pub text: String,
    pub mode: char,
    pub addr: SocketAddrV4,
    pub room: [u8; 8],
    pub route: String,
    pub password: String,
}
pub fn parse_phrase(text: &str) -> Phrase {
    let parts: Vec<_> = text.split('/').collect();
    assert_eq!(parts.len(), 4);
    Phrase {
        text: text.to_owned(),
        mode: parts[0].chars().next().expect("mode"),
        addr: parts[1].parse().expect("phrase address"),
        room: decode_room(parts[2]),
        route: parts[..3].join("/"),
        password: parts[3].to_owned(),
    }
}
pub fn wrong_phrase(phrase: &Phrase) -> String {
    let (head, last) = phrase.text.rsplit_once('-').expect("last word");
    let replacement = match last {
        "abandon" => "ability",
        _ => "abandon",
    };
    format!("{head}-{replacement}")
}
pub fn file_manifest(name: &str, data: &[u8]) -> Vec<u8> {
    format!(
        "{{\"version\":1,\"entries\":[{{\"path\":\"{name}\",\"kind\":\"file\",\
         \"size\":{},\"sha256\":\"{}\"}}]}}",
        data.len(),
        hex(&sha256(data))
    )
    .into_bytes()
}
pub struct Sender {
    pub kid: Kid,
    pub phrase: Phrase,
    pub err: PathBuf,
}
pub fn launch_send(b: &Path, s: &Path, r: Option<SocketAddrV4>, tag: &str) -> Sender {
    let mut cmd = Command::new(BIN);
    cmd.arg("send").arg(s);
    if let Some(addr) = r {
        cmd.arg("--relay").arg(addr.to_string());
    }
    cmd.arg("-y");
    let err = b.join(format!("{tag}.sender.err"));
    let (kid, line) = spawn_line(cmd, &err, WAIT);
    Sender {
        kid,
        phrase: parse_phrase(&line),
        err,
    }
}
pub struct Relay {
    pub kid: Kid,
    pub addr: SocketAddrV4,
    pub err: PathBuf,
    pub work: PathBuf,
}
pub fn spawn_relay(base: &Path, tag: &str) -> Relay {
    let work = base.join(format!("{tag}.relay"));
    private_dir(&work);
    let err = base.join(format!("{tag}.relay.err"));
    let mut cmd = Command::new(BIN);
    cmd.current_dir(&work).args(["relay", "--listen", "127.0.0.1:0"]);
    let (kid, line) = spawn_line(cmd, &err, WAIT);
    let address = line.strip_prefix("LISTEN ").expect("LISTEN line");
    let addr: SocketAddrV4 = address.parse().expect("relay address");
    Relay { kid, addr, err, work }
}
type Spawned = (Kid, PathBuf, PathBuf);
pub fn spawn_receiver(b: &Path, o: &Path, p: &str, t: &str, r: bool) -> Spawned {
    private_dir(o);
    let stdout = b.join(format!("{t}.stdout"));
    let stderr = b.join(format!("{t}.stderr"));
    let mut cmd = Command::new(BIN);
    cmd.args(["receive", "--phrase-stdin", "-y", "-o"]).arg(o);
    if r {
        cmd.arg("--resume");
    }
    let kid = spawn_stdin(cmd, &stdout, &stderr, Some(p));
    (kid, stdout, stderr)
}
pub fn expect_err(kid: &mut Kid, err: &Path, code: i32, needle: &str) -> String {
    let actual = kid.wait_code(WAIT);
    let stderr = text(err);
    assert_eq!(actual, code, "stderr: {stderr}");
    assert!(stderr.contains(needle), "missing {needle}; stderr: {stderr}");
    stderr
}
pub const PAKE_LEN: usize = 33;
pub const FRAME_MAX: usize = 262_173;
const HEADER_LEN: usize = 13;
pub fn send_header(stream: &mut TcpStream, role: u8, room: &[u8; 8]) {
    let mut header = [0u8; HEADER_LEN];
    header[..4].copy_from_slice(b"PFV1");
    header[4] = role;
    header[5..].copy_from_slice(room);
    stream.write_all(&header).expect("header");
}
pub fn read_status(stream: &mut TcpStream) -> u8 {
    let mut status = [0u8; 1];
    stream.read_exact(&mut status).expect("status");
    status[0]
}
#[derive(Clone, Copy)]
pub enum Role {
    Sender,
    Receiver,
}
impl Role {
    pub fn header(self) -> u8 {
        match self {
            Self::Sender => b'S',
            Self::Receiver => b'R',
        }
    }
    pub fn peer(self) -> u8 {
        match self {
            Self::Sender => b'R',
            Self::Receiver => b'S',
        }
    }
}
fn nonce(sequence: u64) -> [u8; 12] {
    let mut value = [0u8; 12];
    value[4..].copy_from_slice(&sequence.to_be_bytes());
    value
}
fn aad(t: &[u8; 32], d: u8, q: u64, len: u32) -> Vec<u8> {
    [&t[..], &[d], &q.to_be_bytes(), &len.to_be_bytes()].concat()
}
pub struct TestPeer {
    pub stream: TcpStream,
    role: Role,
    pub transcript: [u8; 32],
    pub s2r: [u8; 32],
    r2s: [u8; 32],
    out_seq: u64,
    in_seq: u64,
    pub share: [u8; PAKE_LEN],
    pub incoming: Vec<u8>,
    pub outgoing: Vec<u8>,
}
impl TestPeer {
    pub fn new(
        (stream, role): (TcpStream, Role),
        crypto: ([u8; 32], [[u8; 32]; 2]),
        messages: (&[u8], [u8; PAKE_LEN]),
    ) -> Self {
        Self {
            stream,
            role,
            transcript: crypto.0,
            s2r: crypto.1[0],
            r2s: crypto.1[1],
            out_seq: 0,
            in_seq: 0,
            share: messages.1,
            incoming: messages.1.to_vec(),
            outgoing: messages.0.to_vec(),
        }
    }
    fn params(&self, outgoing: bool) -> (&[u8; 32], u8) {
        let dir = u8::from(matches!(self.role, Role::Sender) != outgoing);
        (if dir == 0 { &self.s2r } else { &self.r2s }, dir)
    }
    pub fn confirm_body(&self) -> Vec<u8> {
        let mut body = vec![self.role.header()];
        body.extend_from_slice(&self.transcript);
        body
    }
    pub fn build_wire(&self, kind: u8, body: &[u8]) -> Vec<u8> {
        let (key, direction) = self.params(true);
        let mut m = vec![kind];
        m.extend_from_slice(body);
        let len = u32::try_from(m.len() + 16).expect("frame length");
        let a = aad(&self.transcript, direction, self.out_seq, len);
        let n = nonce(self.out_seq);
        let cipher = ChaCha20Poly1305::new_from_slice(key).expect("key");
        let p = Payload { msg: &m, aad: &a };
        let ct = cipher.encrypt(Nonce::from_slice(&n), p).expect("encrypt");
        let mut wire = len.to_be_bytes().to_vec();
        wire.extend(ct);
        wire
    }
    fn put(&mut self, wire: &[u8], fragmented: bool) {
        self.outgoing.extend_from_slice(wire);
        if fragmented {
            for &byte in wire {
                self.stream.write_all(&[byte]).expect("fragment write");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        } else {
            self.stream.write_all(wire).expect("write frame");
        }
    }
    pub fn write_raw(&mut self, wire: &[u8]) {
        self.put(wire, false);
    }
    pub fn send(&mut self, kind: u8, body: &[u8]) -> Vec<u8> {
        let wire = self.build_wire(kind, body);
        self.write_raw(&wire);
        self.out_seq += 1;
        wire
    }
    pub fn send_confirm(&mut self, fragmented: bool) -> Vec<u8> {
        let body = self.confirm_body();
        let wire = self.build_wire(0x01, &body);
        self.put(&wire, fragmented);
        self.out_seq += 1;
        wire
    }
    fn open(&self, k: &[u8; 32], d: u8, q: u64, c: &[u8]) -> Option<(u8, Vec<u8>)> {
        let len = u32::try_from(c.len()).ok()?;
        let a = aad(&self.transcript, d, q, len);
        let n = nonce(q);
        let cipher = ChaCha20Poly1305::new_from_slice(k).ok()?;
        let p = Payload { msg: c, aad: &a };
        let plain = cipher.decrypt(Nonce::from_slice(&n), p).ok()?;
        let (&kind, body) = plain.split_first()?;
        Some((kind, body.to_vec()))
    }
    pub fn recv(&mut self) -> Result<(u8, Vec<u8>), String> {
        let wire = read_frame(&mut self.stream).map_err(|e| e.to_string())?;
        self.incoming.extend_from_slice(&wire);
        let (sequence, (key, direction)) = (self.in_seq, self.params(false));
        let Some((kind, body)) = self.open(key, direction, sequence, &wire[4..]) else {
            return Err("frame authentication failed".to_owned());
        };
        self.in_seq += 1;
        Ok((kind, body))
    }
    pub fn recv_confirm(&mut self) -> Result<(), String> {
        let (kind, body) = self.recv()?;
        let ok = kind == 0x01 && body.len() == 33 && body[0] == self.role.peer();
        if !ok || body[1..] != self.transcript[..] {
            return Err("invalid CONFIRM".to_owned());
        }
        Ok(())
    }
}
