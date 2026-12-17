//! Fixed protocol, path, capacity, buffer, and timeout limits.

use std::time::Duration;

// Phrase, room, and pairing header sizes.
pub(crate) const PHRASE_WORDS: usize = 7;
pub(crate) const WORD_INDEX_MASK: u16 = 0x07ff;
pub(crate) const MAX_PHRASE_ASCII_BYTES: usize = 256;
pub(crate) const ROOM_BYTES: usize = 8;
pub(crate) const ROOM_HEX_BYTES: usize = ROOM_BYTES * 2;
pub(crate) const PAIRING_HEADER_BYTES: usize = 4 + 1 + ROOM_BYTES;

// Cryptographic and framing sizes.
pub(crate) const PAKE_SHARE_BYTES: usize = 33;
pub(crate) const HASH_BYTES: usize = 32;
pub(crate) const SHA256_HEX_BYTES: usize = 64;
pub(crate) const KEY_BYTES: usize = 32;
pub(crate) const AEAD_TAG_BYTES: usize = 16;
pub(crate) const AEAD_NONCE_BYTES: usize = 12;
pub(crate) const FRAME_LENGTH_BYTES: usize = 4;
pub(crate) const FRAME_TYPE_BYTES: usize = 1;
pub(crate) const DATA_FIXED_BODY_BYTES: usize = 4 + 8;
pub(crate) const CHUNK_BYTES: usize = 256 * 1024;
pub(crate) const MAX_NON_DATA_BODY_BYTES: usize = CHUNK_BYTES;
pub(crate) const MIN_FRAME_CIPHERTEXT_BYTES: usize = FRAME_TYPE_BYTES + AEAD_TAG_BYTES;
pub(crate) const MAX_FRAME_CIPHERTEXT_BYTES: usize =
    FRAME_TYPE_BYTES + DATA_FIXED_BODY_BYTES + CHUNK_BYTES + AEAD_TAG_BYTES;
#[allow(dead_code)]
pub(crate) const PROTOCOL_SEQ_START: u64 = 0;

// Manifest and path limits.
pub(crate) const MANIFEST_VERSION: u32 = 1;
pub(crate) const MIN_MANIFEST_ENTRIES: usize = 1;
pub(crate) const MAX_MANIFEST_ENTRIES: usize = 10_000;
pub(crate) const MAX_MANIFEST_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_PATH_COMPONENT_BYTES: usize = 240;
pub(crate) const MAX_RELATIVE_PATH_BYTES: usize = 1024;
pub(crate) const MAX_PATH_DEPTH: usize = 64;
pub(crate) const MAX_FILE_BYTES: u64 = 1 << 40;
pub(crate) const MAX_TOTAL_BYTES: u64 = 1 << 40;
pub(crate) const RESERVED_ROOT_PREFIX: &str = ".phrase-ferry-";

// Relay capacity and buffering.
pub(crate) const MAX_RELAY_ROOMS: usize = 16;
pub(crate) const MAX_RELAY_PENDING_HEADERS: usize = 16;
pub(crate) const RELAY_DIRECTION_BUFFER_BYTES: usize = 64 * 1024;

// Timeouts, heartbeats, and progress cadence.
pub(crate) const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const PAIRING_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const PAIRING_WAIT_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const BUSINESS_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const RELAY_ROOM_IDLE_TIMEOUT: Duration = Duration::from_secs(330);
pub(crate) const MANUAL_CONFIRM_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const PEER_CONFIRMATION_GRACE: Duration = Duration::from_secs(10);
pub(crate) const MAX_BUSY_INTERVAL: Duration = Duration::from_secs(30);
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
