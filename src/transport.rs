use self::PairingStatus::{BadHeader, Busy as StatusBusy, NoRoom, Paired, Registered};
use self::TransportIoError as E;
use crate::crypto::{MSG_COMMITTED, SecureChannel};
use crate::error::{
    AppError,
    ErrorCode::{self, Busy, Net, Protocol, Room as RoomError, Timeout},
};
use crate::limits::{PAIRING_HEADER_BYTES, PAIRING_HEADER_TIMEOUT, ROOM_BYTES, TCP_CONNECT_TIMEOUT};
use crate::manifest::Sha256Digest;
use std::io::{
    self,
    ErrorKind::{Interrupted, TimedOut, WouldBlock},
    Read, Write,
};
use std::net::{SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
type Res<T> = Result<T, AppError>;
type Io<T> = Result<T, E>;
pub(crate) type Room = [u8; ROOM_BYTES];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Sender = 0x53,
    Receiver = 0x52,
}
impl Role {
    pub(crate) const fn as_byte(self) -> u8 {
        self as u8
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PairingStatus {
    Registered = 0x01,
    Paired = 0x02,
    NoRoom = 0x03,
    Busy = 0x04,
    BadHeader = 0x05,
}
impl PairingStatus {
    pub(crate) const fn as_byte(self) -> u8 {
        self as u8
    }
}
pub(crate) struct PairingHeader {
    pub(crate) role: Role,
    pub(crate) room: Room,
}
pub(crate) struct Connection {
    channel: SecureChannel,
    stream: TcpStream,
}
impl Connection {
    pub(crate) fn new(channel: SecureChannel, stream: TcpStream) -> Self {
        Self { channel, stream }
    }
    pub(crate) fn send(&mut self, kind: u8, body: &[u8]) -> Res<()> {
        self.channel.send_frame(&mut self.stream, kind, body)
    }
    pub(crate) fn recv(&mut self, allow_busy: bool) -> Res<Vec<u8>> {
        self.channel.recv_message(&mut self.stream, allow_busy)
    }
    pub(crate) fn busy(&mut self) -> Res<()> {
        self.channel.send_busy(&mut self.stream)
    }
    pub(crate) fn abort_best_effort(&mut self, code: u8) {
        self.channel.send_abort_best_effort(&mut self.stream, code);
    }
    pub(crate) fn decline_best_effort(&mut self) {
        self.channel.send_decline_best_effort(&mut self.stream);
    }
    pub(crate) fn receive_manifest(&mut self, declared_len: usize, expected: &Sha256Digest) -> Res<Vec<u8>> {
        self.channel.recv_manifest(&mut self.stream, declared_len, expected)
    }
    pub(crate) fn send_receipt(&mut self, digest: &[u8]) -> bool {
        const RECEIPT_TIMEOUT: Duration = Duration::from_secs(10);
        self.channel
            .send_frame_wait(&mut self.stream, MSG_COMMITTED, digest, RECEIPT_TIMEOUT)
            .is_ok()
    }
    pub(crate) fn run_with_busy<T, F>(&mut self, interval: Duration, work: F) -> Res<T>
    where
        T: Send,
        F: FnOnce() -> Res<T> + Send,
    {
        thread::scope(|scope| {
            let (sender, receiver) = mpsc::channel();
            let worker = scope.spawn(move || {
                let _ = sender.send(work());
            });
            loop {
                match receiver.recv_timeout(interval) {
                    Ok(result) => {
                        worker.join().map_err(|_| err(ErrorCode::Internal))?;
                        return result;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => self.busy()?,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(err(ErrorCode::Internal));
                    }
                }
            }
        })
    }
}
pub(crate) fn encode_pairing_header(role: Role, room: &Room) -> [u8; PAIRING_HEADER_BYTES] {
    let mut encoded = [0u8; PAIRING_HEADER_BYTES];
    encoded[..5].copy_from_slice(&[b'P', b'F', b'V', b'1', role.as_byte()]);
    encoded[5..].copy_from_slice(room);
    encoded
}
pub(crate) fn parse_pairing_header(bytes: &[u8]) -> Option<PairingHeader> {
    if bytes.len() != PAIRING_HEADER_BYTES || &bytes[..4] != b"PFV1" {
        return None;
    }
    let role = match bytes[4] {
        b'S' => Role::Sender,
        b'R' => Role::Receiver,
        _ => return None,
    };
    let room = bytes[5..].try_into().ok()?;
    Some(PairingHeader { role, room })
}
pub(crate) fn parse_canonical_endpoint(v: &str) -> Option<SocketAddrV4> {
    parse_endpoint(v, false, false)
}
pub(crate) fn parse_send_listen(v: &str) -> Result<SocketAddrV4, AppError> {
    parse_endpoint(v, false, true).ok_or_else(usage_address_error)
}
pub(crate) fn parse_relay_listen(v: &str) -> Result<SocketAddrV4, AppError> {
    parse_endpoint(v, true, true).ok_or_else(usage_address_error)
}
pub(crate) fn parse_relay_target(v: &str) -> Result<SocketAddrV4, AppError> {
    parse_endpoint(v, false, false).ok_or_else(usage_address_error)
}
fn parse_endpoint(v: &str, u: bool, z: bool) -> Option<SocketAddrV4> {
    let address: SocketAddrV4 = v.parse().ok()?;
    let ip = address.ip();
    let valid = address.to_string() == v
        && (address.port() != 0 || z)
        && (!ip.is_unspecified() || u)
        && !ip.is_multicast()
        && !ip.is_broadcast();
    valid.then_some(address)
}
fn usage_address_error() -> AppError {
    AppError::new(ErrorCode::Usage, "Invalid IPv4 address or port")
}
fn err(code: ErrorCode) -> AppError {
    AppError::from_code(code)
}
fn map_net<T>(result: io::Result<T>) -> Res<T> {
    result.map_err(|_| err(Net))
}
#[derive(Clone, Copy)]
pub(crate) struct Deadline(Instant);
impl Deadline {
    pub(crate) fn after(timeout: Duration) -> Self {
        Self(Instant::now() + timeout)
    }
    pub(crate) fn earlier(self, other: Self) -> Self {
        Self(self.0.min(other.0))
    }
    pub(crate) fn is_expired(self) -> bool {
        Instant::now() >= self.0
    }
    fn remaining(self) -> Option<Duration> {
        self.0.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransportIoError {
    Timeout,
    Disconnected,
    #[allow(dead_code)]
    Local,
}
struct Timed<'a>(&'a mut TcpStream, Deadline);
impl Read for Timed<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0
            .set_read_timeout(Some(self.1.remaining().ok_or(io::Error::from(TimedOut))?))?;
        self.0.read(b)
    }
}
impl Write for Timed<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0
            .set_write_timeout(Some(self.1.remaining().ok_or(io::Error::from(TimedOut))?))?;
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0
            .set_write_timeout(Some(self.1.remaining().ok_or(io::Error::from(TimedOut))?))?;
        self.0.flush()
    }
}
fn io_error(error: io::Error) -> E {
    match error.kind() {
        TimedOut | WouldBlock => E::Timeout,
        _ => E::Disconnected,
    }
}
pub(crate) fn read_exact_before(s: &mut TcpStream, b: &mut [u8], d: Deadline) -> Io<()> {
    Timed(s, d).read_exact(b).map_err(io_error)
}
pub(crate) fn write_all_before(s: &mut TcpStream, b: &[u8], d: Deadline) -> Io<()> {
    Timed(s, d).write_all(b).map_err(io_error)
}
pub(crate) fn write_pairing_status(s: &mut TcpStream, st: PairingStatus, d: Deadline) -> Io<()> {
    write_all_before(s, &[st.as_byte()], d)
}
pub(crate) fn read_pairing_status(s: &mut TcpStream, d: Deadline) -> Res<PairingStatus> {
    let mut byte = [0u8; 1];
    read_exact_before(s, &mut byte, d).map_err(network_error)?;
    let index = usize::from(byte[0]).checked_sub(1).ok_or(err(Protocol))?;
    if index >= 5 {
        return Err(err(Protocol));
    }
    Ok([Registered, Paired, NoRoom, StatusBusy, BadHeader][index])
}
fn network_error(error: E) -> AppError {
    match error {
        E::Timeout => err(Timeout),
        _ => err(Net),
    }
}
fn expect_paired(status: PairingStatus) -> Res<()> {
    match status {
        Paired => Ok(()),
        NoRoom => Err(err(RoomError)),
        StatusBusy => Err(err(Busy)),
        _ => Err(err(Protocol)),
    }
}
fn connect_tcp(e: SocketAddrV4, d: Deadline) -> Res<TcpStream> {
    let left = d.remaining().ok_or(err(Timeout))?;
    match TcpStream::connect_timeout(&SocketAddr::V4(e), left) {
        Ok(s) => Ok(s),
        Err(e) if matches!(e.kind(), TimedOut | WouldBlock) => Err(err(Timeout)),
        Err(_) => Err(err(Net)),
    }
}
pub(crate) struct DirectListener(TcpListener, SocketAddrV4);
impl DirectListener {
    pub(crate) fn local_addr(&self) -> SocketAddrV4 {
        self.1
    }
}
pub(crate) fn bind_direct_listener(endpoint: SocketAddrV4) -> Res<DirectListener> {
    let listener = map_net(TcpListener::bind(SocketAddr::V4(endpoint)))?;
    let port = map_net(listener.local_addr())?.port();
    Ok(DirectListener(listener, SocketAddrV4::new(*endpoint.ip(), port)))
}
pub(crate) fn accept_direct_sender(l: DirectListener, room: &Room, wait: Deadline) -> Res<TcpStream> {
    map_net(l.0.set_nonblocking(true))?;
    loop {
        let mut s = match l.0.accept() {
            Ok((s, _)) => map_net(s.set_nonblocking(false)).map(|()| s)?,
            Err(e) if matches!(e.kind(), WouldBlock | Interrupted) => {
                thread::sleep(wait.remaining().ok_or(err(Timeout))?.min(Duration::from_millis(10)));
                continue;
            }
            Err(_) => return Err(err(Net)),
        };
        let hd = wait.earlier(Deadline::after(PAIRING_HEADER_TIMEOUT));
        let mut buf = [0u8; PAIRING_HEADER_BYTES];
        match read_exact_before(&mut s, &mut buf, hd) {
            Ok(()) => {
                let st = match parse_pairing_header(&buf) {
                    Some(h) if h.role == Role::Receiver && h.room == *room => Paired,
                    Some(h) if h.role != Role::Receiver => BadHeader,
                    Some(_) => NoRoom,
                    None => BadHeader,
                };
                if st != Paired {
                    let _ = write_pairing_status(&mut s, st, hd);
                    return Err(err(if st == NoRoom { RoomError } else { Protocol }));
                }
                write_pairing_status(&mut s, Paired, hd).map_err(network_error)?;
                return Ok(s);
            }
            Err(E::Timeout) if wait.is_expired() => return Err(err(Timeout)),
            Err(E::Timeout | E::Disconnected | E::Local) => continue,
        }
    }
}
fn exchange_header(s: &mut TcpStream, role: Role, room: &Room) -> Res<PairingStatus> {
    let d = Deadline::after(PAIRING_HEADER_TIMEOUT);
    write_all_before(s, &encode_pairing_header(role, room), d).map_err(network_error)?;
    read_pairing_status(s, d)
}
pub(crate) fn connect_receiver(e: SocketAddrV4, r: &Room) -> Res<TcpStream> {
    let mut s = connect_tcp(e, Deadline::after(TCP_CONNECT_TIMEOUT))?;
    expect_paired(exchange_header(&mut s, Role::Receiver, r)?)?;
    Ok(s)
}
pub(crate) fn register_relay_sender(e: SocketAddrV4, r: &Room) -> Res<TcpStream> {
    let mut s = connect_tcp(e, Deadline::after(TCP_CONNECT_TIMEOUT))?;
    match exchange_header(&mut s, Role::Sender, r)? {
        Registered => Ok(s),
        NoRoom => Err(err(RoomError)),
        StatusBusy => Err(err(Busy)),
        _ => Err(err(Protocol)),
    }
}
pub(crate) fn wait_for_relay_pairing(s: &mut TcpStream, d: Deadline) -> Res<()> {
    expect_paired(read_pairing_status(s, d)?)
}
