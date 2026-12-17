//! SPAKE2 authentication, key derivation, CONFIRM exchange, and PFV1 framing.
use crate::error::{AbortCode, AppError, ErrorCode};
use crate::limits::{
    AEAD_NONCE_BYTES, AEAD_TAG_BYTES, BUSINESS_IDLE_TIMEOUT, CHUNK_BYTES, DATA_FIXED_BODY_BYTES, FRAME_LENGTH_BYTES,
    HANDSHAKE_TIMEOUT, HASH_BYTES, KEY_BYTES, MAX_FRAME_CIPHERTEXT_BYTES, MAX_MANIFEST_BYTES, MAX_NON_DATA_BODY_BYTES,
    MIN_FRAME_CIPHERTEXT_BYTES, PAKE_SHARE_BYTES,
};
use crate::manifest::Sha256Digest;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const ID_SENDER: &[u8] = b"phrase-ferry/1/send";
const ID_RECEIVER: &[u8] = b"phrase-ferry/1/receive";
const INFO_S2R: &[u8] = b"phrase-ferry/1/s2r";
const INFO_R2S: &[u8] = b"phrase-ferry/1/r2s";
const FRAME_CONFIRM: u8 = 0x01;
pub(crate) const MSG_DECLINE: u8 = 0x02;
pub(crate) const MSG_ABORT: u8 = 0x03;
pub(crate) const MSG_BUSY: u8 = 0x04;
pub(crate) const MSG_OFFER: u8 = 0x10;
pub(crate) const MSG_MANIFEST: u8 = 0x11;
pub(crate) const MSG_ACCEPT: u8 = 0x12;
pub(crate) const MSG_WANT: u8 = 0x20;
pub(crate) const MSG_START: u8 = 0x21;
pub(crate) const MSG_DATA: u8 = 0x22;
pub(crate) const MSG_END: u8 = 0x23;
pub(crate) const MSG_VERIFIED: u8 = 0x24;
pub(crate) const MSG_FINISH: u8 = 0x30;
pub(crate) const MSG_COMMITTED: u8 = 0x31;
const BEST_EFFORT_TIMEOUT: Duration = Duration::from_secs(1);
const AAD_BYTES: usize = HASH_BYTES + 1 + 8 + FRAME_LENGTH_BYTES;
const MIN_IO_TIMEOUT: Duration = Duration::from_millis(1);
type Res<T> = Result<T, AppError>;
type SecretKey = Zeroizing<[u8; KEY_BYTES]>;
type Share = [u8; PAKE_SHARE_BYTES];
type Pake = Spake2<Ed25519Group>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Sender,
    Receiver,
}
pub(crate) trait TimedStream: Read + Write {
    fn set_timeouts(&mut self, timeout: Duration) -> io::Result<()>;
}
impl TimedStream for TcpStream {
    fn set_timeouts(&mut self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))?;
        self.set_write_timeout(Some(timeout))
    }
}
pub(crate) struct SecureChannel {
    role: Role,
    transcript: [u8; HASH_BYTES],
    outbound_key: SecretKey,
    inbound_key: SecretKey,
    outbound_seq: Option<u64>,
    inbound_seq: Option<u64>,
    last_activity: Instant,
    confirmed: bool,
}

pub(crate) fn handshake<S: TimedStream>(
    role: Role,
    password: &[u8],
    route_prefix: &[u8],
    stream: &mut S,
) -> Res<SecureChannel> {
    if u16::try_from(route_prefix.len()).is_err() {
        return Err(AppError::from_code(ErrorCode::Phrase));
    }
    let deadline = checked_deadline(Instant::now(), HANDSHAKE_TIMEOUT)?;
    let password = Password::new(password);
    let sender_id = Identity::new(ID_SENDER);
    let receiver_id = Identity::new(ID_RECEIVER);
    let (state, own_message) = match role {
        Role::Sender => Pake::start_a(&password, &sender_id, &receiver_id),
        Role::Receiver => Pake::start_b(&password, &sender_id, &receiver_id),
    };
    let raw = own_message.to_vec();
    let own: Share = raw.as_slice().try_into().map_err(|_| internal_error())?;
    write_all_until(stream, &own, deadline)
        .and_then(|_| flush_until(stream, deadline))
        .map_err(|e| Phase::Handshake.io(e))?;
    let mut peer = [0u8; PAKE_SHARE_BYTES];
    read_exact_until(stream, &mut peer, deadline).map_err(|e| Phase::Handshake.io(e))?;
    let shared = state.finish(&peer);
    let shared = shared.map_err(|_| AppError::from_code(ErrorCode::Auth))?;
    let shared_bytes: &[u8] = shared.as_ref();
    let ikm = Zeroizing::new(shared_bytes.to_vec());
    drop(shared);
    let transcript = match role {
        Role::Sender => compute_transcript(route_prefix, &own, &peer),
        Role::Receiver => compute_transcript(route_prefix, &peer, &own),
    };
    let hkdf = Hkdf::<Sha256>::new(Some(&transcript[..]), &ikm[..]);
    let mut s2r = Zeroizing::new([0u8; KEY_BYTES]);
    let mut r2s = Zeroizing::new([0u8; KEY_BYTES]);
    hkdf.expand(INFO_S2R, &mut s2r[..]).map_err(|_| internal_error())?;
    hkdf.expand(INFO_R2S, &mut r2s[..]).map_err(|_| internal_error())?;
    drop(ikm);
    let (outbound_key, inbound_key) = match role {
        Role::Sender => (s2r, r2s),
        Role::Receiver => (r2s, s2r),
    };
    let mut channel = SecureChannel {
        role,
        transcript,
        outbound_key,
        inbound_key,
        outbound_seq: Some(0),
        inbound_seq: Some(0),
        last_activity: Instant::now(),
        confirmed: false,
    };
    let mut confirm = [0u8; 1 + HASH_BYTES];
    confirm[0] = b"SR"[role as usize];
    confirm[1..].copy_from_slice(&channel.transcript);
    channel.tx(stream, FRAME_CONFIRM, &confirm, deadline, Phase::Handshake)?;
    let received = channel.rx(stream, deadline, Phase::Handshake)?;
    if received.len() != 2 + HASH_BYTES
        || !received.starts_with(&[FRAME_CONFIRM, b"RS"[role as usize]])
        || received[2..] != channel.transcript[..]
    {
        return Err(AppError::from_code(ErrorCode::Auth));
    }
    channel.confirmed = true;
    channel.last_activity = Instant::now();
    Ok(channel)
}

impl SecureChannel {
    pub(crate) fn send_frame<S: TimedStream>(&mut self, stream: &mut S, kind: u8, body: &[u8]) -> Res<()> {
        if !self.confirmed || kind == FRAME_CONFIRM {
            return Err(AppError::from_code(ErrorCode::Protocol));
        }
        let deadline = checked_deadline(self.last_activity, BUSINESS_IDLE_TIMEOUT)?;
        self.tx(stream, kind, body, deadline, Phase::Business)?;
        self.last_activity = Instant::now();
        Ok(())
    }

    pub(crate) fn send_frame_wait<S: TimedStream>(
        &mut self,
        stream: &mut S,
        kind: u8,
        body: &[u8],
        wait: Duration,
    ) -> Res<()> {
        if !self.confirmed || kind == FRAME_CONFIRM {
            return Err(AppError::from_code(ErrorCode::Protocol));
        }
        let deadline = checked_deadline(Instant::now(), wait)?;
        self.tx(stream, kind, body, deadline, Phase::Business)?;
        self.last_activity = Instant::now();
        Ok(())
    }

    pub(crate) fn recv_frame<S: TimedStream>(&mut self, stream: &mut S) -> Res<Vec<u8>> {
        if !self.confirmed {
            return Err(AppError::from_code(ErrorCode::Protocol));
        }
        let deadline = checked_deadline(self.last_activity, BUSINESS_IDLE_TIMEOUT)?;
        let frame = self.rx(stream, deadline, Phase::Business)?;
        self.last_activity = Instant::now();
        Ok(frame)
    }

    pub(crate) fn recv_frame_wait<S: TimedStream>(&mut self, stream: &mut S, wait: Duration) -> Res<Vec<u8>> {
        if !self.confirmed {
            return Err(AppError::from_code(ErrorCode::Protocol));
        }
        let deadline = checked_deadline(Instant::now(), wait)?;
        let frame = self.rx(stream, deadline, Phase::Business)?;
        self.last_activity = Instant::now();
        Ok(frame)
    }

    pub(crate) fn send_busy<S: TimedStream>(&mut self, stream: &mut S) -> Res<()> {
        self.send_frame(stream, MSG_BUSY, &[])
    }

    pub(crate) fn send_decline_best_effort<S: TimedStream>(&mut self, stream: &mut S) {
        let _ = self.send_frame_wait(stream, MSG_DECLINE, &[], BEST_EFFORT_TIMEOUT);
    }

    pub(crate) fn send_abort_best_effort<S: TimedStream>(&mut self, stream: &mut S, code: u8) {
        let _ = self.send_frame_wait(stream, MSG_ABORT, &[code], BEST_EFFORT_TIMEOUT);
    }

    pub(crate) fn recv_message<S: TimedStream>(&mut self, stream: &mut S, allow_busy: bool) -> Res<Vec<u8>> {
        loop {
            let frame = self.recv_frame(stream)?;
            match frame[0] {
                MSG_DECLINE => {
                    ensure(frame.len() == 1, "DECLINE body must be empty")?;
                    return Err(AppError::from_code(ErrorCode::Declined));
                }
                MSG_ABORT => {
                    ensure(frame.len() == 2, "ABORT body must be one byte")?;
                    let error =
                        AppError::from_peer_abort(frame[1]).ok_or_else(|| protocol_error("ABORT code is invalid"))?;
                    return Err(error);
                }
                MSG_BUSY => {
                    ensure(allow_busy && frame.len() == 1, "Unexpected BUSY message")?;
                }
                _ => return Ok(frame),
            }
        }
    }

    pub(crate) fn recv_manifest<S: TimedStream>(
        &mut self,
        stream: &mut S,
        declared_len: usize,
        expected: &Sha256Digest,
    ) -> Res<Vec<u8>> {
        let mut bytes = Vec::with_capacity(declared_len);
        let mut hasher = Sha256::new();
        while bytes.len() < declared_len {
            let frame = self.recv_message(stream, false)?;
            ensure(frame[0] == MSG_MANIFEST, "Expected MANIFEST message")?;
            let chunk = &frame[1..];
            ensure(
                !chunk.is_empty() && chunk.len() <= MAX_NON_DATA_BODY_BYTES,
                "MANIFEST chunk has an invalid length",
            )?;
            let remaining = declared_len - bytes.len();
            ensure(chunk.len() <= remaining, "MANIFEST exceeds declared length")?;
            ensure(
                chunk.len() >= CHUNK_BYTES || chunk.len() == remaining,
                "Non-final MANIFEST chunk is not 256 KiB",
            )?;
            bytes.extend_from_slice(chunk);
            hasher.update(chunk);
        }
        if &finalize_sha256(hasher) != expected {
            return Err(integrity_abort("Manifest digest does not match OFFER"));
        }
        Ok(bytes)
    }

    fn tx<S: TimedStream>(&mut self, s: &mut S, k: u8, b: &[u8], d: Instant, p: Phase) -> Res<()> {
        if b.len() > max_body(k) {
            return Err(p.invalid());
        }
        let seq = self.outbound_seq.ok_or_else(|| p.invalid())?;
        let tag = 1 + AEAD_TAG_BYTES;
        let len = b.len().checked_add(tag).ok_or_else(|| p.invalid())?;
        if !valid_len(len) {
            return Err(p.invalid());
        }
        let len = len as u32;
        let mut plain = Vec::with_capacity(b.len() + 1);
        plain.push(k);
        plain.extend_from_slice(b);
        let cipher = ChaCha20Poly1305::new_from_slice(&self.outbound_key[..]).map_err(|_| internal_error())?;
        let nonce = make_nonce(seq);
        let aad = make_aad(&self.transcript, self.role as u8, seq, len);
        let payload = Payload { msg: &plain, aad: &aad };
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce), payload)
            .map_err(|_| internal_error())?;
        let len_bytes = len.to_be_bytes();
        write_all_until(s, &len_bytes, d).map_err(|e| p.io(e))?;
        write_all_until(s, &ct, d).map_err(|e| p.io(e))?;
        flush_until(s, d).map_err(|e| p.io(e))?;
        self.outbound_seq = seq.checked_add(1);
        Ok(())
    }

    fn rx<S: TimedStream>(&mut self, s: &mut S, d: Instant, p: Phase) -> Res<Vec<u8>> {
        let seq = self.inbound_seq.ok_or_else(|| p.invalid())?;
        let mut len_bytes = [0u8; FRAME_LENGTH_BYTES];
        read_exact_until(s, &mut len_bytes, d).map_err(|e| p.io(e))?;
        let len = u32::from_be_bytes(len_bytes);
        let clen = len as usize;
        if !valid_len(clen) {
            return Err(p.invalid());
        }
        let mut ct = vec![0u8; clen];
        read_exact_until(s, &mut ct, d).map_err(|e| p.io(e))?;
        let cipher = ChaCha20Poly1305::new_from_slice(&self.inbound_key[..]).map_err(|_| internal_error())?;
        let nonce = make_nonce(seq);
        let aad = make_aad(&self.transcript, 1 - self.role as u8, seq, len);
        let payload = Payload { msg: &ct, aad: &aad };
        let plain = cipher
            .decrypt(Nonce::from_slice(&nonce), payload)
            .map_err(|_| p.aead())?;
        let k = *plain.first().ok_or_else(|| p.invalid())?;
        if p == Phase::Business && k == FRAME_CONFIRM {
            return Err(p.invalid());
        }
        if plain.len() - 1 > max_body(k) {
            return Err(p.invalid());
        }
        self.inbound_seq = seq.checked_add(1);
        Ok(plain)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Handshake,
    Business,
}
impl Phase {
    fn error(self, auth: ErrorCode, business: ErrorCode) -> AppError {
        AppError::from_code(if self as u8 == 0 { auth } else { business })
    }
    fn invalid(self) -> AppError {
        self.error(ErrorCode::Auth, ErrorCode::Protocol)
    }
    fn aead(self) -> AppError {
        self.error(ErrorCode::Auth, ErrorCode::Integrity)
    }
    fn io(self, error: io::Error) -> AppError {
        if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
            timeout_error()
        } else {
            self.error(ErrorCode::Auth, ErrorCode::Net)
        }
    }
}

fn compute_transcript(p: &[u8], s: &Share, r: &Share) -> [u8; HASH_BYTES] {
    let mut hasher = Sha256::new();
    hasher.update(b"PFV1");
    hasher.update((p.len() as u16).to_be_bytes());
    hasher.update(p);
    hasher.update(s);
    hasher.update(r);
    let mut transcript = [0u8; HASH_BYTES];
    transcript.copy_from_slice(&hasher.finalize());
    transcript
}

fn make_nonce(seq: u64) -> [u8; AEAD_NONCE_BYTES] {
    let mut nonce = [0u8; AEAD_NONCE_BYTES];
    nonce[4..].copy_from_slice(&seq.to_be_bytes());
    nonce
}

fn make_aad(t: &[u8; HASH_BYTES], dir: u8, seq: u64, len: u32) -> [u8; AAD_BYTES] {
    let mut aad = [0u8; AAD_BYTES];
    aad[..HASH_BYTES].copy_from_slice(t);
    aad[HASH_BYTES] = dir;
    aad[HASH_BYTES + 1..HASH_BYTES + 9].copy_from_slice(&seq.to_be_bytes());
    aad[HASH_BYTES + 9..].copy_from_slice(&len.to_be_bytes());
    aad
}

fn max_body(k: u8) -> usize {
    if k == MSG_DATA {
        DATA_FIXED_BODY_BYTES + CHUNK_BYTES
    } else {
        MAX_NON_DATA_BODY_BYTES
    }
}

fn valid_len(n: usize) -> bool {
    (MIN_FRAME_CIPHERTEXT_BYTES..=MAX_FRAME_CIPHERTEXT_BYTES).contains(&n)
}

pub(crate) fn ensure(ok: bool, message: &str) -> Res<()> {
    if ok { Ok(()) } else { Err(protocol_error(message)) }
}

pub(crate) fn protocol_error(message: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::Protocol, message)
}

pub(crate) fn integrity_abort(message: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::Integrity, message).with_abort(AbortCode::Protocol)
}

pub(crate) fn internal_error() -> AppError {
    AppError::from_code(ErrorCode::Internal)
}

pub(crate) fn be_u32(bytes: &[u8]) -> Res<u32> {
    let array: [u8; 4] = bytes.try_into().map_err(|_| protocol_error("Truncated u32 field"))?;
    Ok(u32::from_be_bytes(array))
}

pub(crate) fn be_u64(bytes: &[u8]) -> Res<u64> {
    let array: [u8; 8] = bytes.try_into().map_err(|_| protocol_error("Truncated u64 field"))?;
    Ok(u64::from_be_bytes(array))
}

pub(crate) fn digest_from_slice(bytes: &[u8]) -> Res<Sha256Digest> {
    let array: [u8; HASH_BYTES] = bytes
        .try_into()
        .map_err(|_| protocol_error("Digest field has an invalid length"))?;
    Ok(Sha256Digest::from_bytes(array))
}

pub(crate) fn finalize_sha256(hasher: Sha256) -> Sha256Digest {
    let output = hasher.finalize();
    let mut bytes = [0u8; HASH_BYTES];
    bytes.copy_from_slice(&output[..]);
    Sha256Digest::from_bytes(bytes)
}

pub(crate) fn parse_offer(body: &[u8]) -> Res<(usize, Sha256Digest)> {
    ensure(body.len() == 4 + HASH_BYTES, "OFFER body has an invalid length")?;
    let declared_u32 = be_u32(&body[..4])?;
    ensure(declared_u32 != 0, "Manifest length must not be zero")?;
    let declared =
        usize::try_from(declared_u32).map_err(|_| AppError::new(ErrorCode::Limit, "Manifest is too large"))?;
    if declared > MAX_MANIFEST_BYTES {
        return Err(AppError::new(
            ErrorCode::Limit,
            format!("Manifest exceeds {MAX_MANIFEST_BYTES} bytes"),
        ));
    }
    Ok((declared, digest_from_slice(&body[4..])?))
}

pub(crate) fn parse_start(body: &[u8]) -> Res<(u32, u64)> {
    ensure(body.len() == 4 + 8, "START body has an invalid length")?;
    Ok((be_u32(&body[..4])?, be_u64(&body[4..])?))
}

fn checked_deadline(base: Instant, wait: Duration) -> Res<Instant> {
    base.checked_add(wait).ok_or_else(timeout_error)
}

fn prepare_timeout<S: TimedStream>(s: &mut S, d: Instant) -> io::Result<()> {
    let remaining = d
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(io_timeout)?;
    s.set_timeouts(remaining.max(MIN_IO_TIMEOUT))
}

fn read_exact_until<S: TimedStream>(s: &mut S, buf: &mut [u8], d: Instant) -> io::Result<()> {
    let mut offset = 0;
    while offset < buf.len() {
        prepare_timeout(s, d)?;
        match s.read(&mut buf[offset..]) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => offset += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn write_all_until<S: TimedStream>(s: &mut S, buf: &[u8], d: Instant) -> io::Result<()> {
    let mut offset = 0;
    while offset < buf.len() {
        prepare_timeout(s, d)?;
        match s.write(&buf[offset..]) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => offset += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn flush_until<S: TimedStream>(s: &mut S, d: Instant) -> io::Result<()> {
    loop {
        prepare_timeout(s, d)?;
        match s.flush() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn io_timeout() -> io::Error {
    io::Error::new(ErrorKind::TimedOut, "operation deadline elapsed")
}
fn timeout_error() -> AppError {
    AppError::from_code(ErrorCode::Timeout)
}
