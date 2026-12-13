//! Crab pointer wire format.

use std::fmt;

/// Canonical first line for newly serialized Crab pointers, without the trailing LF.
pub const VERSION_LINE: &str = "version https://crab.build/spec/v1";

/// First line emitted by Crab releases before the spec moved to crab.build.
pub const LEGACY_VERSION_LINE: &str = "version https://crab.dev/spec/v1";

/// Maximum total byte length of a serialized pointer.
pub const MAX_POINTER_SIZE: usize = 256;

/// Parsed crab pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pointer {
    /// Blake3 hash of the original file content.
    pub file_hash: [u8; 32],
    /// Size of the original file in bytes.
    pub size: u64,
    /// Optional shard hash hint for cold-cache smudge fast path.
    pub shard_hint: Option<[u8; 32]>,
}

/// Parse failure for the Crab pointer wire format.
/// UTF-8 and integer failures retain their underlying error through
/// [`std::error::Error::source`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerParseError {
    kind: PointerParseErrorKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PointerParseErrorKind {
    Format(String),
    Utf8(std::str::Utf8Error),
    Size {
        value: String,
        source: std::num::ParseIntError,
    },
}

impl PointerParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            kind: PointerParseErrorKind::Format(message.into()),
        }
    }
}

impl fmt::Display for PointerParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            PointerParseErrorKind::Format(message) => f.write_str(message),
            PointerParseErrorKind::Utf8(source) => {
                write!(f, "pointer is not valid UTF-8: {source}")
            }
            PointerParseErrorKind::Size { value, source } => {
                write!(f, "invalid size {value:?}: {source}")
            }
        }
    }
}

impl std::error::Error for PointerParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            PointerParseErrorKind::Format(_) => None,
            PointerParseErrorKind::Utf8(source) => Some(source),
            PointerParseErrorKind::Size { source, .. } => Some(source),
        }
    }
}

type Result<T> = std::result::Result<T, PointerParseError>;

impl Pointer {
    /// Deserialize a pointer from its on-wire byte representation.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_POINTER_SIZE {
            return Err(PointerParseError::new(format!(
                "pointer too large: {} bytes (max {})",
                bytes.len(),
                MAX_POINTER_SIZE,
            )));
        }

        let text = std::str::from_utf8(bytes).map_err(|source| PointerParseError {
            kind: PointerParseErrorKind::Utf8(source),
        })?;

        let mut lines = text.split('\n');

        let version_line = lines
            .next()
            .ok_or_else(|| PointerParseError::new("pointer is empty"))?;
        if !is_supported_version_line(version_line) {
            return Err(PointerParseError::new(format!(
                "unexpected version line: {version_line:?}",
            )));
        }

        let hash_line = lines
            .next()
            .ok_or_else(|| PointerParseError::new("missing file-hash line"))?;
        let hex_str = hash_line
            .strip_prefix("file-hash ")
            .ok_or_else(|| PointerParseError::new(format!("bad file-hash line: {hash_line:?}")))?;
        let file_hash = parse_hex32(hex_str)?;

        let size_line = lines
            .next()
            .ok_or_else(|| PointerParseError::new("missing size line"))?;
        let size_str = size_line
            .strip_prefix("size ")
            .ok_or_else(|| PointerParseError::new(format!("bad size line: {size_line:?}")))?;
        let size: u64 = size_str.parse().map_err(|source| PointerParseError {
            kind: PointerParseErrorKind::Size {
                value: size_str.to_owned(),
                source,
            },
        })?;

        let shard_hint = match lines.next() {
            Some(line) if !line.is_empty() => match line.strip_prefix("shard-hint ") {
                Some(hex) => Some(parse_hex32(hex)?),
                None => None,
            },
            Some(_) | None => None,
        };

        Ok(Self {
            file_hash,
            size,
            shard_hint,
        })
    }

    /// Serialize the pointer to its on-wire byte representation.
    #[must_use]
    pub fn serialize(&self) -> Vec<u8> {
        let hex = hex_encode(&self.file_hash);
        let mut s = format!("{VERSION_LINE}\nfile-hash {hex}\nsize {}\n", self.size);
        if let Some(ref hint) = self.shard_hint {
            s.push_str("shard-hint ");
            s.push_str(&hex_encode(hint));
            s.push('\n');
        }
        debug_assert!(s.len() <= MAX_POINTER_SIZE);
        s.into_bytes()
    }

    /// Return a copy with the given shard hint attached.
    #[must_use]
    pub fn with_shard_hint(mut self, hint: [u8; 32]) -> Self {
        self.shard_hint = Some(hint);
        self
    }
}

/// Fast detection heuristic: classify a blob as a Crab pointer without
/// fully parsing it.
#[must_use]
pub fn is_pointer(bytes: &[u8]) -> bool {
    if bytes.len() > MAX_POINTER_SIZE {
        return false;
    }

    if bytes.last() != Some(&b'\n') {
        return false;
    }

    let Some(version_end) = bytes.iter().position(|byte| *byte == b'\n') else {
        return false;
    };
    let Ok(version_line) = std::str::from_utf8(&bytes[..version_end]) else {
        return false;
    };
    if !is_supported_version_line(version_line) {
        return false;
    }

    #[allow(clippy::naive_bytecount)]
    let line_count = bytes.iter().filter(|&&b| b == b'\n').count();
    if line_count != 3 && line_count != 4 {
        return false;
    }

    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };

    let lines: Vec<&str> = text.split('\n').collect();
    if lines.last() != Some(&"") {
        return false;
    }
    let content_lines = &lines[..lines.len() - 1];

    let Some(hex_str) = content_lines
        .get(1)
        .and_then(|l| l.strip_prefix("file-hash "))
    else {
        return false;
    };
    if hex_str.len() != 64 || !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }

    let Some(size_str) = content_lines.get(2).and_then(|l| l.strip_prefix("size ")) else {
        return false;
    };
    if size_str.is_empty() || !size_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }

    if let Some(line4) = content_lines.get(3)
        && let Some(hint_hex) = line4.strip_prefix("shard-hint ")
        && (hint_hex.len() != 64 || !hint_hex.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return false;
    }

    true
}

/// Return whether a version line identifies a supported Crab pointer format.
#[must_use]
pub fn is_supported_version_line(line: &str) -> bool {
    line == VERSION_LINE || line == LEGACY_VERSION_LINE
}

fn parse_hex32(hex: &str) -> Result<[u8; 32]> {
    if hex.len() != 64 {
        return Err(PointerParseError::new(format!(
            "file-hash must be 64 hex chars, got {}",
            hex.len(),
        )));
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        let hi = hex_nibble(hex.as_bytes()[i * 2])?;
        let lo = hex_nibble(hex.as_bytes()[i * 2 + 1])?;
        *byte = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(PointerParseError::new(format!(
            "invalid hex character: {b:#04x}",
        ))),
    }
}

/// Encode 32 bytes as a 64-character lowercase hex string.
#[must_use]
pub fn hex_encode(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
#[path = "pointer_tests.rs"]
mod tests;
