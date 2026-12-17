//! Stable error codes, process exit statuses, ABORT mapping, and redacted rendering.
use std::fmt::{self, Write as _};
use std::path::Path;
pub(crate) const EXIT_OK: u8 = 0;
pub(crate) const EXIT_USAGE: u8 = 2;
pub(crate) const EXIT_SOURCE: u8 = 3;
pub(crate) const EXIT_NETWORK: u8 = 4;
pub(crate) const EXIT_AUTH: u8 = 5;
pub(crate) const EXIT_DECLINED: u8 = 6;
pub(crate) const EXIT_STAGING: u8 = 7;
pub(crate) const EXIT_PROTOCOL: u8 = 8;
pub(crate) const EXIT_IO: u8 = 9;
pub(crate) const EXIT_INTERNAL: u8 = 10;
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AbortCode {
    Source = 3,
    Network = 4,
    Staging = 7,
    Protocol = 8,
    Io = 9,
    Internal = 10,
}
impl AbortCode {
    pub(crate) const fn as_u8(self) -> u8 {
        self as u8
    }
    pub(crate) const fn from_u8(value: u8) -> Option<Self> {
        match value {
            3 => Some(Self::Source),
            4 => Some(Self::Network),
            7 => Some(Self::Staging),
            8 => Some(Self::Protocol),
            9 => Some(Self::Io),
            10 => Some(Self::Internal),
            _ => None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorCode {
    Usage,
    Phrase,
    Tty,
    Input,
    Limit,
    Changed,
    Net,
    Timeout,
    Room,
    Busy,
    Unconfirmed,
    Auth,
    Declined,
    Path,
    Exists,
    Partial,
    Resume,
    Protocol,
    Integrity,
    Io,
    Random,
    Internal,
    Peer(AbortCode),
}
impl ErrorCode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "E_USAGE",
            Self::Phrase => "E_PHRASE",
            Self::Tty => "E_TTY",
            Self::Input => "E_INPUT",
            Self::Limit => "E_LIMIT",
            Self::Changed => "E_CHANGED",
            Self::Net => "E_NET",
            Self::Timeout => "E_TIMEOUT",
            Self::Room => "E_ROOM",
            Self::Busy => "E_BUSY",
            Self::Unconfirmed => "E_UNCONFIRMED",
            Self::Auth => "E_AUTH",
            Self::Declined => "E_DECLINED",
            Self::Path => "E_PATH",
            Self::Exists => "E_EXISTS",
            Self::Partial => "E_PARTIAL",
            Self::Resume => "E_RESUME",
            Self::Protocol => "E_PROTOCOL",
            Self::Integrity => "E_INTEGRITY",
            Self::Io => "E_IO",
            Self::Random => "E_RANDOM",
            Self::Internal => "E_INTERNAL",
            Self::Peer(_) => "E_PEER",
        }
    }
    pub(crate) const fn exit_code(self) -> u8 {
        match self {
            Self::Usage | Self::Phrase | Self::Tty => EXIT_USAGE,
            Self::Input | Self::Limit | Self::Changed => EXIT_SOURCE,
            Self::Net | Self::Timeout | Self::Room | Self::Busy | Self::Unconfirmed => EXIT_NETWORK,
            Self::Auth => EXIT_AUTH,
            Self::Declined => EXIT_DECLINED,
            Self::Path | Self::Exists | Self::Partial | Self::Resume => EXIT_STAGING,
            Self::Protocol | Self::Integrity => EXIT_PROTOCOL,
            Self::Io => EXIT_IO,
            Self::Random | Self::Internal => EXIT_INTERNAL,
            Self::Peer(abort) => abort.as_u8(),
        }
    }
    const fn default_abort(self) -> Option<AbortCode> {
        match self {
            Self::Input | Self::Limit | Self::Changed => Some(AbortCode::Source),
            Self::Net | Self::Timeout | Self::Room | Self::Busy | Self::Unconfirmed => Some(AbortCode::Network),
            Self::Path | Self::Exists | Self::Partial | Self::Resume => Some(AbortCode::Staging),
            Self::Protocol => Some(AbortCode::Protocol),
            Self::Io => Some(AbortCode::Io),
            Self::Random | Self::Internal => Some(AbortCode::Internal),
            Self::Usage | Self::Phrase | Self::Tty => None,
            Self::Auth | Self::Declined | Self::Integrity | Self::Peer(_) => None,
        }
    }
}
pub(crate) struct AppError {
    code: ErrorCode,
    message: String,
    abort: Option<AbortCode>,
}
impl AppError {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let message = sanitize_text(message.into());
        Self {
            code,
            message,
            abort: code.default_abort(),
        }
    }
    pub(crate) fn from_code(code: ErrorCode) -> Self {
        let message = match code {
            ErrorCode::Usage => "Invalid command line",
            ErrorCode::Phrase => "Invalid phrase",
            ErrorCode::Tty => "Interactive terminal required",
            ErrorCode::Input => "Input is missing, unreadable, or unsupported",
            ErrorCode::Limit => "Transfer exceeds a supported limit",
            ErrorCode::Changed => "Source changed during transfer",
            ErrorCode::Net => "Network connection failed",
            ErrorCode::Timeout => "Operation timed out",
            ErrorCode::Room => "Pairing room was not found",
            ErrorCode::Busy => "Resource or room is busy",
            ErrorCode::Unconfirmed => {
                "Transfer was committed locally, but the receipt was not received; \
                 verify the destination before retrying"
            }
            ErrorCode::Auth => "Pairing failed",
            ErrorCode::Declined => "Transfer declined",
            ErrorCode::Path => "Unsafe path",
            ErrorCode::Exists => "Destination already exists",
            ErrorCode::Partial => "An incomplete transfer exists; use --resume to continue",
            ErrorCode::Resume => "Resume data does not match this transfer",
            ErrorCode::Protocol => "Protocol error",
            ErrorCode::Integrity => "Integrity check failed",
            ErrorCode::Io => "Local I/O operation failed",
            ErrorCode::Random => "Secure random source failed",
            ErrorCode::Internal => "Internal error",
            ErrorCode::Peer(_) => "Peer aborted the transfer",
        };
        Self::new(code, message)
    }
    pub(crate) fn with_path(code: ErrorCode, prefix: &str, path: &Path) -> Self {
        Self::new(code, format!("{prefix} {}", quote_path(path)))
    }
    pub(crate) fn with_abort(mut self, abort: AbortCode) -> Self {
        self.abort = Some(abort);
        self
    }
    pub(crate) fn from_peer_abort(value: u8) -> Option<Self> {
        let abort = AbortCode::from_u8(value)?;
        let message = format!("Peer aborted with exit code {}", abort.as_u8());
        Some(Self::new(ErrorCode::Peer(abort), message))
    }
    #[allow(dead_code)]
    pub(crate) fn from_pairing_rejection(status: u8) -> Option<Self> {
        match status {
            0x03 => Some(Self::from_code(ErrorCode::Room)),
            0x04 => Some(Self::from_code(ErrorCode::Busy)),
            0x05 => Some(Self::from_code(ErrorCode::Protocol)),
            _ => None,
        }
    }
    pub(crate) const fn exit_code(&self) -> u8 {
        self.code.exit_code()
    }
    pub(crate) const fn abort_byte(&self) -> Option<u8> {
        match self.abort {
            Some(code) => Some(code.as_u8()),
            None => None,
        }
    }
}
impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error[{}] {}", self.code.as_str(), self.message)
    }
}
impl fmt::Debug for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
impl std::error::Error for AppError {}
pub(crate) fn quote_text(value: &str) -> String {
    let encoded = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned());
    sanitize_text(encoded)
}
pub(crate) fn quote_path(path: &Path) -> String {
    quote_text(&path.to_string_lossy())
}
fn sanitize_text(input: String) -> String {
    let mut output = String::with_capacity(input.len());
    for character in input.chars() {
        if needs_escaping(character) {
            let mut encoded = [0u16; 2];
            for &unit in character.encode_utf16(&mut encoded).iter() {
                let _ = write!(output, "\\u{unit:04x}");
            }
        } else {
            output.push(character);
        }
    }
    output
}
fn needs_escaping(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}
