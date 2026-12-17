#![allow(dead_code)]
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    AToB = 0,
    BToA = 1,
}
impl Direction {
    pub const A_TO_B: Self = Self::AToB;
    pub const B_TO_A: Self = Self::BToA;
    pub const S2R: Self = Self::AToB;
    pub const R2S: Self = Self::BToA;
    fn index(self) -> usize {
        self as usize
    }
    pub fn opposite(self) -> Self {
        match self {
            Self::AToB => Self::BToA,
            Self::BToA => Self::AToB,
        }
    }
}
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    A = 0,
    B = 1,
}
impl Side {
    fn index(self) -> usize {
        self as usize
    }
    fn peer(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
    fn write_direction(self) -> Direction {
        match self {
            Self::A => Direction::AToB,
            Self::B => Direction::BToA,
        }
    }
    fn read_direction(self) -> Direction {
        self.write_direction().opposite()
    }
}
struct State {
    channels: [Vec<u8>; 2],
    read_pos: [usize; 2],
    recorded: [Vec<u8>; 2],
    write_closed: [bool; 2],
    alive: [bool; 2],
    aborted: bool,
}
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}
impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn abort(&self) {
        let mut state = self.lock();
        state.aborted = true;
        self.changed.notify_all();
    }
}
fn stream_error(kind: io::ErrorKind, message: &'static str) -> io::Error {
    io::Error::new(kind, message)
}
fn writes_finished(state: &State, direction: Direction) -> bool {
    let (writer, target) = match direction {
        Direction::AToB => (Side::A, Side::B),
        Direction::BToA => (Side::B, Side::A),
    };
    let (w, t) = (writer.index(), target.index());
    !state.alive[w] || state.write_closed[w] || !state.alive[t]
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordedTraffic {
    pub a_to_b: Vec<u8>,
    pub b_to_a: Vec<u8>,
}
impl RecordedTraffic {
    pub fn direction(&self, direction: Direction) -> &[u8] {
        match direction {
            Direction::AToB => &self.a_to_b,
            Direction::BToA => &self.b_to_a,
        }
    }
    pub fn sender_to_receiver(&self) -> &[u8] {
        self.direction(Direction::S2R)
    }
    pub fn receiver_to_sender(&self) -> &[u8] {
        self.direction(Direction::R2S)
    }
    pub fn total_len(&self) -> usize {
        self.a_to_b.len() + self.b_to_a.len()
    }
}
#[derive(Clone)]
pub struct Recorder {
    shared: Arc<Shared>,
}
impl Recorder {
    pub fn bytes(&self, direction: Direction) -> Vec<u8> {
        let state = self.shared.lock();
        state.recorded[direction.index()].clone()
    }
    pub fn a_to_b(&self) -> Vec<u8> {
        self.bytes(Direction::A_TO_B)
    }
    pub fn b_to_a(&self) -> Vec<u8> {
        self.bytes(Direction::B_TO_A)
    }
    pub fn sender_to_receiver(&self) -> Vec<u8> {
        self.bytes(Direction::S2R)
    }
    pub fn receiver_to_sender(&self) -> Vec<u8> {
        self.bytes(Direction::R2S)
    }
    pub fn len(&self, direction: Direction) -> usize {
        let state = self.shared.lock();
        state.recorded[direction.index()].len()
    }
    pub fn total_len(&self) -> usize {
        let state = self.shared.lock();
        state.recorded[0].len() + state.recorded[1].len()
    }
    pub fn snapshot(&self) -> RecordedTraffic {
        let state = self.shared.lock();
        RecordedTraffic {
            a_to_b: state.recorded[Direction::AToB.index()].clone(),
            b_to_a: state.recorded[Direction::BToA.index()].clone(),
        }
    }
    pub fn wait_for_len(&self, dir: Direction, min: usize, timeout: Duration) -> io::Result<()> {
        let index = dir.index();
        let deadline = Instant::now() + timeout;
        let mut state = self.shared.lock();
        loop {
            if state.recorded[index].len() >= min {
                return Ok(());
            }
            if state.aborted {
                return Err(stream_error(io::ErrorKind::ConnectionAborted, "aborted"));
            }
            if writes_finished(&state, dir) {
                return Err(stream_error(io::ErrorKind::UnexpectedEof, "closed"));
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(stream_error(io::ErrorKind::TimedOut, "timeout"));
            }
            let left = deadline.saturating_duration_since(now);
            let wait = self.shared.changed.wait_timeout(state, left);
            state = wait.unwrap_or_else(PoisonError::into_inner).0;
        }
    }
    pub fn wait_for(&self, dir: Direction, min: usize, timeout: Duration) -> io::Result<Vec<u8>> {
        self.wait_for_len(dir, min, timeout)?;
        Ok(self.bytes(dir))
    }
    pub fn abort(&self) {
        self.shared.abort();
    }
    pub fn is_aborted(&self) -> bool {
        self.shared.lock().aborted
    }
}
pub struct RecordedStream {
    side: Side,
    shared: Arc<Shared>,
    max_read_chunk: Option<usize>,
    max_write_chunk: Option<usize>,
}
impl RecordedStream {
    fn new(side: Side, shared: Arc<Shared>) -> Self {
        Self {
            side,
            shared,
            max_read_chunk: None,
            max_write_chunk: None,
        }
    }
    pub fn pair() -> (Self, Self, Recorder) {
        recording_pair()
    }
    pub fn recorder(&self) -> Recorder {
        Recorder {
            shared: Arc::clone(&self.shared),
        }
    }
    pub fn set_max_read_chunk(&mut self, max: Option<usize>) {
        assert_ne!(max, Some(0), "chunk limit must be positive");
        self.max_read_chunk = max;
    }
    pub fn set_max_write_chunk(&mut self, max: Option<usize>) {
        assert_ne!(max, Some(0), "chunk limit must be positive");
        self.max_write_chunk = max;
    }
    pub fn with_max_read_chunk(mut self, max: usize) -> Self {
        self.set_max_read_chunk(Some(max));
        self
    }
    pub fn with_max_write_chunk(mut self, max: usize) -> Self {
        self.set_max_write_chunk(Some(max));
        self
    }
    pub fn close_write(&mut self) -> io::Result<()> {
        let mut state = self.shared.lock();
        if state.aborted {
            return Err(stream_error(io::ErrorKind::BrokenPipe, "aborted"));
        }
        let index = self.side.index();
        state.write_closed[index] = true;
        self.shared.changed.notify_all();
        Ok(())
    }
    pub fn abort(&self) {
        self.shared.abort();
    }
    pub fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let deadline = Instant::now() + timeout;
        self.read_inner(buf, Some(deadline))
    }
    fn read_inner(&mut self, buf: &mut [u8], deadline: Option<Instant>) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let channel = self.side.read_direction().index();
        let peer = self.side.peer();
        let max = self.max_read_chunk.unwrap_or(buf.len()).min(buf.len());
        let mut state = self.shared.lock();
        loop {
            if state.aborted {
                return Err(stream_error(io::ErrorKind::ConnectionReset, "aborted"));
            }
            let pos = state.read_pos[channel];
            let available = state.channels[channel].len() - pos;
            if available > 0 {
                let n = available.min(max);
                buf[..n].copy_from_slice(&state.channels[channel][pos..pos + n]);
                state.read_pos[channel] = pos + n;
                if state.read_pos[channel] == state.channels[channel].len() {
                    state.channels[channel].clear();
                    state.read_pos[channel] = 0;
                }
                return Ok(n);
            }
            if state.write_closed[peer.index()] {
                return Ok(0);
            }
            let Some(end) = deadline else {
                let wait = self.shared.changed.wait(state);
                state = wait.unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let now = Instant::now();
            if now >= end {
                return Err(stream_error(io::ErrorKind::TimedOut, "timeout"));
            }
            let left = end.saturating_duration_since(now);
            let wait = self.shared.changed.wait_timeout(state, left);
            state = wait.unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}
impl Read for RecordedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_inner(buf, None)
    }
}
impl Write for RecordedStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let index = self.side.write_direction().index();
        let target = self.side.peer();
        let limit = self.max_write_chunk.unwrap_or(buf.len()).min(buf.len());
        let mut state = self.shared.lock();
        if state.aborted {
            return Err(stream_error(io::ErrorKind::BrokenPipe, "aborted"));
        }
        if state.write_closed[self.side.index()] {
            return Err(stream_error(io::ErrorKind::BrokenPipe, "write closed"));
        }
        if !state.alive[target.index()] {
            return Err(stream_error(io::ErrorKind::BrokenPipe, "peer closed"));
        }
        state.channels[index].extend_from_slice(&buf[..limit]);
        state.recorded[index].extend_from_slice(&buf[..limit]);
        self.shared.changed.notify_all();
        Ok(limit)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.shared.lock().aborted {
            return Err(stream_error(io::ErrorKind::BrokenPipe, "aborted"));
        }
        Ok(())
    }
}
impl Drop for RecordedStream {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.alive[self.side.index()] = false;
        state.write_closed[self.side.index()] = true;
        self.shared.changed.notify_all();
    }
}
pub fn recording_pair() -> (RecordedStream, RecordedStream, Recorder) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            channels: [Vec::new(), Vec::new()],
            read_pos: [0, 0],
            recorded: [Vec::new(), Vec::new()],
            write_closed: [false, false],
            alive: [true, true],
            aborted: false,
        }),
        changed: Condvar::new(),
    });
    let recorder = Recorder {
        shared: Arc::clone(&shared),
    };
    let a = RecordedStream::new(Side::A, Arc::clone(&shared));
    let b = RecordedStream::new(Side::B, shared);
    (a, b, recorder)
}
pub fn pair() -> (RecordedStream, RecordedStream, Recorder) {
    recording_pair()
}
