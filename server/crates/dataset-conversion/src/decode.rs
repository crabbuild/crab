use std::io::{BufRead, Read};

pub(super) enum Unit {
    Latin1,
    Utf16(Utf16),
}

/// Python `utf-16` decoding: a leading BOM picks the byte order, otherwise
/// little-endian, and unpaired surrogates fail.
#[derive(Default)]
pub(super) struct Utf16 {
    started: bool,
    big_endian: bool,
    odd: Option<u8>,
    high: Option<u16>,
}

impl Utf16 {
    fn decode(&mut self, bytes: &[u8], out: &mut String) -> std::io::Result<()> {
        for &byte in bytes {
            let Some(first) = self.odd.take() else {
                self.odd = Some(byte);
                continue;
            };
            let pair = [first, byte];
            if !self.started {
                self.started = true;
                match pair {
                    [0xFF, 0xFE] => continue,
                    [0xFE, 0xFF] => {
                        self.big_endian = true;
                        continue;
                    }
                    _ => {}
                }
            }
            let unit = if self.big_endian {
                u16::from_be_bytes(pair)
            } else {
                u16::from_le_bytes(pair)
            };
            let code = match (self.high.take(), unit) {
                (None, 0xD800..=0xDBFF) => {
                    self.high = Some(unit);
                    continue;
                }
                (Some(high), 0xDC00..=0xDFFF) => {
                    0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(unit) - 0xDC00)
                }
                (None, unit) => u32::from(unit),
                (Some(_), _) => return Err(invalid_utf16()),
            };
            out.push(char::from_u32(code).ok_or_else(invalid_utf16)?);
        }
        Ok(())
    }

    fn finish(&self) -> std::io::Result<()> {
        match (self.odd, self.high) {
            (None, None) => Ok(()),
            _ => Err(invalid_utf16()),
        }
    }
}

fn invalid_utf16() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "Invalid UTF-16 input")
}

/// Transcodes a `latin-1` or `utf-16` Data_File to UTF-8, as Python does
/// before `datasets` parses it.
pub(super) struct Decode<R> {
    input: R,
    unit: Unit,
    out: String,
    at: usize,
}

impl<R: BufRead> Decode<R> {
    pub(super) fn new(input: R, unit: Unit) -> Self {
        Self {
            input,
            unit,
            out: String::new(),
            at: 0,
        }
    }
}

impl<R: BufRead> Read for Decode<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        while self.at == self.out.len() {
            self.out.clear();
            self.at = 0;
            let bytes = self.input.fill_buf()?;
            let length = bytes.len();
            if length == 0 {
                if let Unit::Utf16(state) = &self.unit {
                    state.finish()?;
                }
                return Ok(0);
            }
            match &mut self.unit {
                Unit::Latin1 => self.out.extend(bytes.iter().copied().map(char::from)),
                Unit::Utf16(state) => state.decode(bytes, &mut self.out)?,
            }
            self.input.consume(length);
        }
        let length = buffer.len().min(self.out.len() - self.at);
        buffer[..length].copy_from_slice(&self.out.as_bytes()[self.at..self.at + length]);
        self.at += length;
        Ok(length)
    }
}
