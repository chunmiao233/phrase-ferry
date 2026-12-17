#![allow(dead_code, unused_imports)]
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
const FRAME_MAX: usize = 262_173;
#[derive(Clone, Default)]
pub struct Rec {
    pub c2s: Vec<u8>,
    pub s2c: Vec<u8>,
}
type Records = Arc<Mutex<Vec<Rec>>>;
fn bind() -> (TcpListener, SocketAddrV4) {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = match listener.local_addr().unwrap() {
        SocketAddr::V4(addr) => addr,
        _ => panic!("expected IPv4"),
    };
    (listener, addr)
}
fn forward(mut src: TcpStream, mut dst: TcpStream, mut on: impl FnMut(&[u8])) {
    let mut buf = [0u8; 8192];
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        on(&buf[..n]);
        if dst.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = dst.shutdown(Shutdown::Write);
}
fn capture_connection(client: TcpStream, up: SocketAddrV4, index: usize, recs: Records) {
    let server = TcpStream::connect(SocketAddr::V4(up)).unwrap();
    let client_read = client.try_clone().unwrap();
    let server_write = server.try_clone().unwrap();
    let recs_in = Arc::clone(&recs);
    let thread = thread::spawn(move || {
        forward(client_read, server_write, |bytes| {
            let mut guard = recs_in.lock().expect("capture lock");
            guard[index].c2s.extend_from_slice(bytes);
        });
    });
    forward(server, client, |bytes| {
        let mut guard = recs.lock().expect("capture lock");
        guard[index].s2c.extend_from_slice(bytes);
    });
    thread.join().unwrap();
}
pub struct Capture(pub SocketAddrV4, Records, mpsc::Receiver<()>);
impl Capture {
    pub fn finish(self) -> Vec<Rec> {
        for _ in 0..2 {
            self.2.recv_timeout(WAIT).expect("capture completion");
        }
        self.1.lock().expect("capture lock").clone()
    }
}
pub fn start_capture(up: SocketAddrV4) -> Capture {
    let (listener, addr) = bind();
    let recs = Arc::new(Mutex::new(vec![Rec::default(); 2]));
    let (tx, done) = mpsc::channel();
    let shared = Arc::clone(&recs);
    thread::spawn(move || {
        for index in 0..2 {
            let (client, _) = listener.accept().unwrap();
            let (recs, tx) = (Arc::clone(&shared), tx.clone());
            thread::spawn(move || {
                capture_connection(client, up, index, recs);
                let _ = tx.send(());
            });
        }
    });
    Capture(addr, recs, done)
}
fn frame_forward(mut src: TcpStream, mut dst: TcpStream, sender: bool, seen: Arc<AtomicBool>) {
    let mut header = [0u8; 13];
    if src.read_exact(&mut header).is_err() || dst.write_all(&header).is_err() {
        return;
    }
    let mut pake = [0u8; 33];
    if src.read_exact(&mut pake).is_err() || dst.write_all(&pake).is_err() {
        return;
    }
    loop {
        let mut prefix = [0u8; 4];
        if src.read_exact(&mut prefix).is_err() {
            break;
        }
        let length = u32::from_be_bytes(prefix) as usize;
        if !(17..=FRAME_MAX).contains(&length) {
            break;
        }
        let mut body = vec![0u8; length];
        if src.read_exact(&mut body).is_err() {
            break;
        }
        if sender && length == 49 {
            seen.store(true, Ordering::SeqCst);
        }
        if !sender && seen.load(Ordering::SeqCst) && length == 49 {
            let _ = src.shutdown(Shutdown::Both);
            let _ = dst.shutdown(Shutdown::Both);
            return;
        }
        if dst.write_all(&prefix).is_err() || dst.write_all(&body).is_err() {
            return;
        }
    }
    let _ = dst.shutdown(Shutdown::Write);
}
fn drop_connection(client: TcpStream, up: SocketAddrV4, sender: bool, seen: Arc<AtomicBool>) {
    let server = TcpStream::connect(SocketAddr::V4(up)).unwrap();
    let client_read = client.try_clone().unwrap();
    let server_write = server.try_clone().unwrap();
    let thread = thread::spawn(move || frame_forward(client_read, server_write, sender, seen));
    forward(server, client, |_| {});
    thread.join().unwrap();
}
pub fn start_drop_receipt(up: SocketAddrV4) -> SocketAddrV4 {
    let (listener, addr) = bind();
    let seen = Arc::new(AtomicBool::new(false));
    thread::spawn(move || {
        let (first, _) = listener.accept().unwrap();
        let flag = Arc::clone(&seen);
        thread::spawn(move || drop_connection(first, up, true, flag));
        let (second, _) = listener.accept().unwrap();
        thread::spawn(move || drop_connection(second, up, false, seen));
    });
    addr
}
fn limited(src: TcpStream, mut dst: TcpStream, limit: usize, a: TcpStream, b: TcpStream) {
    let mut reader = src.take(limit as u64);
    let copied = std::io::copy(&mut reader, &mut dst).unwrap_or(0);
    let _ = dst.shutdown(Shutdown::Write);
    if copied == limit as u64 {
        let _ = a.shutdown(Shutdown::Both);
        let _ = b.shutdown(Shutdown::Both);
    }
}
fn relay_pair(client: TcpStream, up: SocketAddrV4, limit: Option<usize>) {
    let server = TcpStream::connect(SocketAddr::V4(up)).unwrap();
    let client_read = client.try_clone().unwrap();
    let server_write = server.try_clone().unwrap();
    let thread = thread::spawn(move || forward(client_read, server_write, |_| {}));
    let client_write = client.try_clone().unwrap();
    let server_read = server.try_clone().unwrap();
    match limit {
        Some(limit) => limited(server_read, client_write, limit, client, server),
        None => forward(server_read, client_write, |_| {}),
    }
    thread.join().unwrap();
}
pub fn start_cut(upstream: SocketAddrV4, limit: usize) -> SocketAddrV4 {
    let (listener, addr) = bind();
    thread::spawn(move || {
        for index in 0..2 {
            let (client, _) = listener.accept().unwrap();
            let limit = (index == 1).then_some(limit);
            thread::spawn(move || relay_pair(client, upstream, limit));
        }
    });
    addr
}
use crate::WAIT;
