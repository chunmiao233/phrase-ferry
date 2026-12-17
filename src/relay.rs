use crate::transport::PairingStatus::{BadHeader, Busy, NoRoom, Paired, Registered};
use crate::{
    error::{AppError, ErrorCode},
    limits::*,
    transport::*,
};
use std::collections::{HashMap, hash_map::Entry};
use std::io::{self, ErrorKind as K, Read, Write};
use std::net::{Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};
const REAPER_INTERVAL: Duration = Duration::from_millis(250);
const IO_POLL_INTERVAL: Duration = Duration::from_millis(500);
type Rooms = HashMap<Room, Option<(Instant, TcpStream)>>;
struct RelayState(Rooms, usize);
pub(crate) fn run(listen: SocketAddrV4) -> Result<(), AppError> {
    let listener = TcpListener::bind(listen).map_err(|_| AppError::from_code(ErrorCode::Net))?;
    let local = listener.local_addr().map_err(|_| AppError::from_code(ErrorCode::Net))?;
    let SocketAddr::V4(bound) = local else {
        return Err(AppError::from_code(ErrorCode::Internal));
    };
    let state = Arc::new(Mutex::new(RelayState(HashMap::new(), 0)));
    let reap = Arc::clone(&state);
    thread::Builder::new()
        .spawn(move || {
            loop {
                sweep(&mut lock(&reap));
                thread::sleep(REAPER_INTERVAL);
            }
        })
        .map_err(|_| AppError::from_code(ErrorCode::Internal))?;
    let mut out = io::stdout().lock();
    writeln!(out, "LISTEN {bound}").map_err(|_| AppError::from_code(ErrorCode::Io))?;
    out.flush().map_err(|_| AppError::from_code(ErrorCode::Io))?;
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if accept_retry(e.kind()) => continue,
            Err(_) => return Err(AppError::from_code(ErrorCode::Net)),
        };
        if lock(&state).1 >= MAX_RELAY_PENDING_HEADERS {
            continue;
        }
        lock(&state).1 += 1;
        let deadline = Deadline::after(PAIRING_HEADER_TIMEOUT);
        let owned = Arc::clone(&state);
        let spawned = thread::Builder::new().spawn(move || handle(stream, &owned, deadline));
        if spawned.is_err() {
            lock(&state).1 -= 1;
        }
    }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn accept_retry(kind: K) -> bool {
    matches!(
        kind,
        K::WouldBlock | K::Interrupted | K::ConnectionAborted | K::ConnectionReset
    )
}
fn sweep(state: &mut RelayState) {
    state.0.retain(|_, entry| match entry {
        Some((at, stream)) => at.elapsed() < PAIRING_WAIT_TIMEOUT && !gone(stream),
        None => true,
    });
}
fn gone(s: &TcpStream) -> bool {
    let mut b = [0; 1];
    s.set_nonblocking(true).is_err()
        || !matches!(s.peek(&mut b), Err(e) if matches!(e.kind(), K::WouldBlock | K::Interrupted))
        || s.set_nonblocking(false).is_err()
}
fn handle(mut stream: TcpStream, state: &Mutex<RelayState>, deadline: Deadline) {
    let mut header = [0; PAIRING_HEADER_BYTES];
    let ok = read_exact_before(&mut stream, &mut header, deadline).is_ok();
    lock(state).1 -= 1;
    if !ok {
        return;
    }
    let Some(parsed) = parse_pairing_header(&header) else {
        return status(&mut stream, BadHeader, deadline);
    };
    match parsed.role {
        Role::Sender => {
            let mut st = lock(state);
            sweep(&mut st);
            if st.0.contains_key(&parsed.room) || st.0.len() >= MAX_RELAY_ROOMS {
                drop(st);
                return status(&mut stream, Busy, deadline);
            }
            if write_pairing_status(&mut stream, Registered, deadline).is_ok() {
                let _ = st.0.insert(parsed.room, Some((Instant::now(), stream)));
            }
        }
        Role::Receiver => {
            let mut sender = {
                let mut st = lock(state);
                sweep(&mut st);
                let Entry::Occupied(mut slot) = st.0.entry(parsed.room) else {
                    return status(&mut stream, NoRoom, deadline);
                };
                match slot.get() {
                    None => return status(&mut stream, Busy, deadline),
                    Some((at, _)) if at.elapsed() >= PAIRING_WAIT_TIMEOUT => {
                        let _ = slot.remove();
                        return status(&mut stream, NoRoom, deadline);
                    }
                    Some(_) => slot.insert(None).expect("waiting room").1,
                }
            };
            let sent = write_pairing_status(&mut sender, Paired, deadline).is_ok();
            if !sent || write_pairing_status(&mut stream, Paired, deadline).is_err() {
                let _ = lock(state).0.remove(&parsed.room);
                let _ = sender.shutdown(Shutdown::Both);
                if !sent {
                    status(&mut stream, NoRoom, deadline);
                }
                return;
            }
            forward_pair(parsed.room, sender, stream, state);
        }
    }
}
fn status(stream: &mut TcpStream, status: PairingStatus, deadline: Deadline) {
    let _ = write_pairing_status(stream, status, deadline);
}
fn clone_ready(stream: &TcpStream) -> Option<TcpStream> {
    let timeout = Some(IO_POLL_INTERVAL);
    stream.set_read_timeout(timeout).ok()?;
    stream.set_write_timeout(timeout).ok()?;
    stream.try_clone().ok()
}
fn forward_pair(room: Room, sender: TcpStream, receiver: TcpStream, state: &Mutex<RelayState>) {
    let (Some(a), Some(b)) = (clone_ready(&sender), clone_ready(&receiver)) else {
        let _ = lock(state).0.remove(&room);
        return;
    };
    let last = Arc::new(Mutex::new(Instant::now()));
    let worker_last = Arc::clone(&last);
    let spawned = thread::Builder::new().spawn(move || forward_direction(a, b, worker_last));
    if let Ok(worker) = spawned {
        forward_direction(receiver, sender, last);
        let _ = worker.join();
    }
    let _ = lock(state).0.remove(&room);
}
fn forward_direction(mut source: TcpStream, mut dest: TcpStream, last: Arc<Mutex<Instant>>) {
    let mut buf = vec![0; RELAY_DIRECTION_BUFFER_BYTES];
    while lock(&last).elapsed() < RELAY_ROOM_IDLE_TIMEOUT {
        match source.read(&mut buf) {
            Err(e) if retryable(e.kind()) => continue,
            Err(_) => break,
            Ok(0) => {
                let _ = dest.shutdown(Shutdown::Write);
                return;
            }
            Ok(n) => {
                *lock(&last) = Instant::now();
                if !write_backpressured(&mut dest, &buf[..n], &last) {
                    break;
                }
            }
        }
    }
    shutdown_pair(&source, &dest);
}
fn write_backpressured(dest: &mut TcpStream, mut data: &[u8], last: &Mutex<Instant>) -> bool {
    while !data.is_empty() && lock(last).elapsed() < RELAY_ROOM_IDLE_TIMEOUT {
        match dest.write(data) {
            Err(e) if retryable(e.kind()) => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => {
                data = &data[n..];
                *lock(last) = Instant::now();
            }
        }
    }
    data.is_empty()
}
fn shutdown_pair(first: &TcpStream, second: &TcpStream) {
    let _ = (first.shutdown(Shutdown::Both), second.shutdown(Shutdown::Both));
}
fn retryable(kind: K) -> bool {
    matches!(kind, K::Interrupted | K::WouldBlock | K::TimedOut)
}
