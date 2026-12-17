#![allow(dead_code, unused_imports)]
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
pub const BIN: &str = env!("CARGO_BIN_EXE_phrase-ferry");
pub const WAIT: Duration = Duration::from_secs(30);
pub struct Kid(Option<Child>);
impl Kid {
    pub fn new(child: Child) -> Self {
        Self(Some(child))
    }
    pub fn wait_code(&mut self, timeout: Duration) -> i32 {
        let start = Instant::now();
        loop {
            if let Some(status) = self.0.as_mut().expect("child").try_wait().unwrap() {
                self.0.take();
                return status.code().unwrap_or(-1);
            }
            if start.elapsed() >= timeout {
                self.kill();
                panic!("child process timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    pub fn kill(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    pub fn running(&mut self) -> bool {
        let child = self.0.as_mut().expect("child");
        child.try_wait().expect("wait").is_none()
    }
}
impl Drop for Kid {
    fn drop(&mut self) {
        self.kill();
    }
}
pub fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}
pub fn spawn_line(mut cmd: Command, err: &Path, timeout: Duration) -> (Kid, String) {
    cmd.stdout(Stdio::piped())
        .stderr(std::fs::File::create(err).expect("stderr file"));
    let mut child = cmd.spawn().expect("spawn");
    let stdout = child.stdout.take().expect("stdout pipe");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = tx.send(result);
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok(line)) if !line.trim().is_empty() => (Kid::new(child), line.trim().to_owned()),
        other => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("expected stdout line: {other:?}");
        }
    }
}
pub fn spawn_stdin(mut cmd: Command, out: &Path, err: &Path, input: Option<&str>) -> Kid {
    let stdio = input.map(|_| Stdio::piped()).unwrap_or_else(Stdio::null);
    cmd.stdin(stdio)
        .stdout(std::fs::File::create(out).expect("stdout file"))
        .stderr(std::fs::File::create(err).expect("stderr file"));
    let mut child = cmd.spawn().expect("spawn");
    if let Some(data) = input {
        let mut stdin = child.stdin.take().expect("stdin pipe");
        writeln!(stdin, "{data}").expect("stdin");
    }
    Kid::new(child)
}
pub fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
pub fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes(bytes[offset..offset + 8].try_into().unwrap())
}
pub fn hash_at(bytes: &[u8], offset: usize) -> [u8; 32] {
    bytes[offset..offset + 32].try_into().unwrap()
}
pub fn read_frame(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut prefix = [0u8; 4];
    stream.read_exact(&mut prefix)?;
    let length = u32::from_be_bytes(prefix) as usize;
    if !(17..=262_173).contains(&length) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut wire = vec![0u8; length + 4];
    wire[..4].copy_from_slice(&prefix);
    stream.read_exact(&mut wire[4..])?;
    Ok(wire)
}
