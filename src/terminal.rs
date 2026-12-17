use crate::{
    error::{AppError, ErrorCode},
    limits::*,
};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use zeroize::Zeroizing;
const PHRASE_LINE_MAX_RAW_BYTES: usize = MAX_PHRASE_ASCII_BYTES + 2;
pub(crate) struct SecretPhrase(Zeroizing<String>);
impl std::ops::Deref for SecretPhrase {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        self.0.as_str()
    }
}
impl std::fmt::Debug for SecretPhrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretPhrase([REDACTED])")
    }
}
pub(crate) fn preflight_send(yes: bool) -> Result<(), AppError> {
    if yes || (io::stdin().is_terminal() && io::stderr().is_terminal()) {
        return Ok(());
    }
    Err(AppError::from_code(ErrorCode::Tty))
}
pub(crate) fn preflight_receive(phrase_from_stdin: bool, yes: bool) -> Result<(), AppError> {
    if phrase_from_stdin && !yes {
        return Err(AppError::from_code(ErrorCode::Usage));
    }
    preflight_send(yes)
}
pub(crate) fn read_phrase_from_stdin() -> Result<SecretPhrase, AppError> {
    read_phrase_line(&mut io::stdin().lock())
}
pub(crate) fn read_phrase_from_tty() -> Result<SecretPhrase, AppError> {
    let raw = rpassword::prompt_password("Phrase: ").map_err(|error| {
        if error.kind() == io::ErrorKind::InvalidData {
            AppError::from_code(ErrorCode::Phrase)
        } else {
            AppError::from_code(ErrorCode::Tty)
        }
    })?;
    let raw = Zeroizing::new(raw);
    normalize_phrase_line(raw.as_bytes())
}
pub(crate) fn confirm_send() -> Result<bool, AppError> {
    confirm("Send to the paired receiver? [y/N] ")
}
pub(crate) fn confirm_receive() -> Result<bool, AppError> {
    confirm("Accept transfer? [y/N] ")
}
fn read_phrase_line<R: BufRead>(reader: &mut R) -> Result<SecretPhrase, AppError> {
    let mut raw = Zeroizing::new(Vec::with_capacity(PHRASE_LINE_MAX_RAW_BYTES));
    let mut limited = reader.take(PHRASE_LINE_MAX_RAW_BYTES as u64);
    while let Err(error) = limited.read_until(b'\n', &mut raw) {
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(AppError::from_code(ErrorCode::Phrase));
        }
    }
    if raw.len() == PHRASE_LINE_MAX_RAW_BYTES && raw.last() != Some(&b'\n') {
        return Err(AppError::from_code(ErrorCode::Phrase));
    }
    normalize_phrase_line(raw.as_slice())
}
fn normalize_phrase_line(raw: &[u8]) -> Result<SecretPhrase, AppError> {
    let p = raw
        .strip_suffix(b"\n")
        .map_or(raw, |l| l.strip_suffix(b"\r").unwrap_or(l));
    if p.is_empty() || p.len() > MAX_PHRASE_ASCII_BYTES || !p.iter().all(u8::is_ascii_graphic) {
        return Err(AppError::from_code(ErrorCode::Phrase));
    }
    let text = std::str::from_utf8(p).map_err(|_| AppError::from_code(ErrorCode::Phrase))?;
    Ok(SecretPhrase(Zeroizing::new(text.to_owned())))
}
fn read_confirmation_answer<R: Read>(reader: &mut R) -> io::Result<bool> {
    let (mut token, mut byte) = ([0u8; 3], [0u8; 1]);
    let (mut len, mut trailing) = (0usize, false);
    loop {
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) if byte[0].is_ascii_whitespace() => trailing |= len != 0,
            Ok(_) if trailing || len >= 3 => len = 4,
            Ok(_) => {
                token[len] = byte[0].to_ascii_lowercase();
                len += 1;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok((len == 1 && token[0] == b'y') || (len == 3 && &token == b"yes"))
}
fn confirm(prompt: &str) -> Result<bool, AppError> {
    if !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
        return Err(AppError::from_code(ErrorCode::Tty));
    }
    let mut output = io::stderr().lock();
    output
        .write_all(prompt.as_bytes())
        .map_err(|_| AppError::from_code(ErrorCode::Tty))?;
    output.flush().map_err(|_| AppError::from_code(ErrorCode::Tty))?;
    let (sender, receiver) = mpsc::channel();
    let _worker = std::thread::Builder::new().spawn(move || {
        let accepted = read_confirmation_answer(&mut io::stdin().lock()).unwrap_or(false);
        let _ = sender.send(accepted);
    });
    match receiver.recv_timeout(MANUAL_CONFIRM_TIMEOUT) {
        Ok(accepted) => Ok(accepted),
        Err(RecvTimeoutError::Timeout) => Err(AppError::from_code(ErrorCode::Timeout)),
        Err(RecvTimeoutError::Disconnected) => Err(AppError::from_code(ErrorCode::Internal)),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    #[test]
    fn parses_confirmation_and_phrase_lines() {
        assert!(read_confirmation_answer(&mut Cursor::new(b" \tYeS \r\n".to_vec())).unwrap());
        assert!(!read_confirmation_answer(&mut Cursor::new(b"y n\n".to_vec())).unwrap());
        assert_eq!(&*normalize_phrase_line(b"phrase\n").unwrap(), "phrase");
    }
}
