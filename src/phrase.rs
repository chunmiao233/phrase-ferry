use crate::error::{AppError, ErrorCode};
use crate::limits::*;
use crate::transport::{Room, parse_canonical_endpoint};
use bip39::Language;
use std::{fmt, net::SocketAddrV4};
use zeroize::Zeroizing;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteMode {
    Direct,
    Relay,
}
impl RouteMode {
    fn as_char(self) -> char {
        ['d', 'r'][self as usize]
    }
    fn from_segment(segment: &str) -> Option<Self> {
        [("d", Self::Direct), ("r", Self::Relay)]
            .into_iter()
            .find_map(|(name, mode)| (segment == name).then_some(mode))
    }
}
pub(crate) struct Phrase(RouteMode, SocketAddrV4, Room, Zeroizing<String>);
impl Phrase {
    pub(crate) fn parse(input: &str) -> Result<Self, AppError> {
        Self::parse_inner(input).ok_or_else(|| AppError::from_code(ErrorCode::Phrase))
    }
    fn parse_inner(input: &str) -> Option<Self> {
        if input.len() > MAX_PHRASE_ASCII_BYTES || !input.is_ascii() {
            return None;
        }
        let mut parts = input.split('/');
        let mode = RouteMode::from_segment(parts.next()?)?;
        let endpoint = parse_canonical_endpoint(parts.next()?)?;
        let room = parse_room_hex(parts.next()?)?;
        let password = parts.next()?;
        if parts.next().is_some() || !valid_password(password) {
            return None;
        }
        let password = Zeroizing::new(password.to_owned());
        Some(Self(mode, endpoint, room, password))
    }
    pub(crate) fn mode(&self) -> RouteMode {
        self.0
    }
    pub(crate) fn endpoint(&self) -> SocketAddrV4 {
        self.1
    }
    pub(crate) fn room(&self) -> &Room {
        &self.2
    }
    pub(crate) fn pake_password(&self) -> &[u8] {
        self.3.as_bytes()
    }
    pub(crate) fn handshake_prefix(&self) -> String {
        format!("{}/{}/{}", self.0.as_char(), self.1, encode_room_hex(&self.2))
    }
    pub(crate) fn render(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("{}/{}", self.handshake_prefix(), self.3.as_str()))
    }
}
impl fmt::Debug for Phrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Phrase {{ mode: {:?}, endpoint: {} }}", self.0, self.1)
    }
}
pub(crate) fn generate_phrase(mode: RouteMode, endpoint: SocketAddrV4) -> Result<Phrase, AppError> {
    generate_phrase_with_source(mode, endpoint, &mut |b| getrandom::fill(b).is_ok())
}
fn generate_phrase_with_source(
    mode: RouteMode,
    endpoint: SocketAddrV4,
    fill: &mut impl FnMut(&mut [u8]) -> bool,
) -> Result<Phrase, AppError> {
    if !is_dialable(endpoint) {
        return Err(AppError::new(ErrorCode::Usage, "Endpoint is not dialable"));
    }
    let mut room = [0; ROOM_BYTES];
    if !fill(&mut room) {
        return Err(AppError::from_code(ErrorCode::Random));
    }
    let mut raw = Zeroizing::new([0; PHRASE_WORDS * 2]);
    if !fill(&mut raw[..]) {
        return Err(AppError::from_code(ErrorCode::Random));
    }
    let words = Language::English.word_list();
    let password = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| words[usize::from(u16::from_le_bytes([c[0], c[1]]) & WORD_INDEX_MASK)])
        .collect::<Vec<_>>()
        .join("-");
    Ok(Phrase(mode, endpoint, room, Zeroizing::new(password)))
}
fn is_dialable(endpoint: SocketAddrV4) -> bool {
    let ip = *endpoint.ip();
    endpoint.port() != 0 && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()
}
fn valid_password(value: &str) -> bool {
    let words = Language::English.word_list();
    value.split('-').count() == PHRASE_WORDS && value.split('-').all(|word| words.contains(&word))
}
fn parse_room_hex(value: &str) -> Option<Room> {
    if value.len() != ROOM_HEX_BYTES || !value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    Some(u64::from_str_radix(value, 16).ok()?.to_be_bytes())
}
fn encode_room_hex(room: &Room) -> String {
    format!("{:016x}", u64::from_be_bytes(*room))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn generation_round_trip_and_random_failure() {
        let indices = [0, 2047, 2047, 0, 1, 10, 2046];
        let room = [0, 1, 10, 15, 16, 128, 171, 255];
        let mut fill = |buf: &mut [u8]| {
            if buf.len() == ROOM_BYTES {
                buf.copy_from_slice(&room);
            } else {
                for (i, slot) in buf.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let raw = u16::try_from(indices[i]).unwrap() | 0xf800;
                    slot.copy_from_slice(&raw.to_le_bytes());
                }
            }
            true
        };
        let endpoint = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 7448);
        let phrase = generate_phrase_with_source(RouteMode::Direct, endpoint, &mut fill).unwrap();
        let password = indices.map(|i| Language::English.word_list()[i]).join("-");
        let expected = format!("d/127.0.0.1:7448/00010a0f1080abff/{password}");
        assert_eq!(phrase.render().as_str(), expected.as_str());
        assert!(!format!("{phrase:?}").contains(&password));
        assert_eq!(Phrase::parse(&expected).unwrap().render().as_str(), expected.as_str());
        for fail in [0, 1] {
            let calls = Cell::new(0);
            let mut fill = |_: &mut [u8]| calls.replace(calls.get() + 1) != fail;
            let error = generate_phrase_with_source(RouteMode::Direct, endpoint, &mut fill).unwrap_err();
            assert_eq!(error.exit_code(), 10);
        }
    }
}
