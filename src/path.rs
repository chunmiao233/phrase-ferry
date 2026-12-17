use crate::error::{AppError, ErrorCode as E, quote_path, quote_text};
use crate::limits::{MAX_PATH_COMPONENT_BYTES, MAX_PATH_DEPTH, MAX_RELATIVE_PATH_BYTES, RESERVED_ROOT_PREFIX};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RelativePath(String);
impl RelativePath {
    pub(crate) fn parse(raw: String) -> Result<Self, AppError> {
        validate_relative_path(&raw)?;
        Ok(Self(raw))
    }
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
    pub(crate) fn components(&self) -> std::str::Split<'_, char> {
        self.0.split('/')
    }
    pub(crate) fn root_name(&self) -> &str {
        self.0.split('/').next().unwrap_or("")
    }
    pub(crate) fn parent(&self) -> Option<&str> {
        self.0.rsplit_once('/').map(|(parent, _)| parent)
    }
    #[allow(dead_code)]
    pub(crate) fn join_under(&self, base: &Path) -> PathBuf {
        let mut output = base.to_path_buf();
        for component in self.components() {
            output.push(component);
        }
        output
    }
    pub(crate) fn conflict_key(&self) -> String {
        self.components()
            .map(component_conflict_key)
            .collect::<Vec<_>>()
            .join("/")
    }
}
fn validate_relative_path(raw: &str) -> Result<(), AppError> {
    if raw.is_empty() {
        return Err(path_error("Relative path is empty"));
    }
    if raw.len() > MAX_RELATIVE_PATH_BYTES {
        return Err(limit_error(format!(
            "Relative path exceeds {MAX_RELATIVE_PATH_BYTES} UTF-8 bytes"
        )));
    }
    for (index, component) in raw.split('/').enumerate() {
        if index >= MAX_PATH_DEPTH {
            return Err(limit_error(format!(
                "Relative path exceeds {MAX_PATH_DEPTH} components"
            )));
        }
        validate_component(component, index == 0)?;
    }
    Ok(())
}
fn validate_component(component: &str, is_root: bool) -> Result<(), AppError> {
    if component.is_empty() {
        return Err(path_error("Path contains an empty component"));
    }
    if component.len() > MAX_PATH_COMPONENT_BYTES {
        return Err(limit_error(format!(
            "Path component exceeds {MAX_PATH_COMPONENT_BYTES} UTF-8 bytes"
        )));
    }
    let quoted = quote_text(component);
    if matches!(component, "." | "..") {
        return Err(path_error(format!("Dot path segments are not allowed: {quoted}")));
    }
    if component.ends_with(' ') || component.ends_with('.') {
        return Err(path_error(format!(
            "Path component ends with a space or period: {quoted}"
        )));
    }
    if component.chars().any(is_forbidden_component_char) {
        return Err(path_error(format!(
            "Path component contains forbidden characters: {quoted}"
        )));
    }
    if is_windows_device_name(component) {
        return Err(path_error(format!("Windows device names are not allowed: {quoted}")));
    }
    if is_root && has_reserved_root_prefix(component) {
        return Err(path_error(format!(
            "Root name uses the reserved prefix {RESERVED_ROOT_PREFIX:?}: {quoted}"
        )));
    }
    Ok(())
}
fn has_reserved_root_prefix(component: &str) -> bool {
    component
        .get(..RESERVED_ROOT_PREFIX.len())
        .map(|prefix| prefix.eq_ignore_ascii_case(RESERVED_ROOT_PREFIX))
        .unwrap_or(false)
}
fn is_forbidden_component_char(character: char) -> bool {
    character.is_control()
        || "\\/<>:\"|?*".contains(character)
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
fn is_windows_device_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component);
    let stem = stem.trim_end_matches([' ', '.']);
    if stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
    {
        return true;
    }
    let prefix = stem.get(..3).unwrap_or("");
    if !prefix.eq_ignore_ascii_case("COM") && !prefix.eq_ignore_ascii_case("LPT") {
        return false;
    }
    matches!(
        stem.get(3..).unwrap_or(""),
        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{00b9}" | "\u{00b2}" | "\u{00b3}"
    )
}
pub(crate) fn validate_os_component(name: &OsStr, is_root: bool) -> Result<String, AppError> {
    let Some(component) = name.to_str() else {
        let path = quote_path(Path::new(name));
        return Err(path_error(format!("Path component is not valid UTF-8: {path}")));
    };
    validate_component(component, is_root)?;
    Ok(component.to_owned())
}
pub(crate) fn extract_root_name(source: &Path) -> Result<String, AppError> {
    let resolved = if source.file_name().is_none() {
        Some(fs::canonicalize(source).map_err(|_| {
            let path = quote_path(source);
            AppError::new(E::Io, format!("Cannot resolve source path: {path}"))
        })?)
    } else {
        None
    };
    let name = source
        .file_name()
        .or_else(|| resolved.as_deref().and_then(Path::file_name));
    let Some(name) = name else {
        let path = quote_path(source);
        return Err(path_error(format!("Source path has no normal final component: {path}")));
    };
    validate_os_component(name, true)
}
fn component_conflict_key(component: &str) -> String {
    component.nfc().collect::<String>().to_lowercase().nfc().collect()
}
fn path_error(message: impl Into<String>) -> AppError {
    AppError::new(E::Path, message)
}
fn limit_error(message: impl Into<String>) -> AppError {
    AppError::new(E::Limit, message)
}
