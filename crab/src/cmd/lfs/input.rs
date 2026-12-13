//! Bounded whole-request admission for line-delimited LFS operands.

use std::io::{self, BufRead, Read};
use tokio_util::sync::CancellationToken;

use crate::core::error::{Result, check_cancelled};
use crate::git::process::MAX_CAPTURE_BYTES;

const MAX_LINE_BYTES: u64 = 1024 * 1024;

pub(super) fn read_stdin_lines(cancel: &CancellationToken) -> Result<Vec<String>> {
    read_lines(std::io::stdin().lock(), MAX_CAPTURE_BYTES, cancel)
}

fn read_lines(
    mut input: impl BufRead,
    limit: u64,
    cancel: &CancellationToken,
) -> Result<Vec<String>> {
    let mut values = Vec::new();
    let mut line = Vec::new();
    let mut remaining_input = limit;
    let mut remaining_inventory = limit;
    loop {
        check_cancelled(cancel)?;
        line.clear();
        let available = remaining_input.min(MAX_LINE_BYTES);
        let read = input
            .by_ref()
            .take(available.saturating_add(1))
            .read_until(b'\n', &mut line)?;
        check_cancelled(cancel)?;
        if read == 0 {
            return Ok(values);
        }
        if read as u64 > available {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LFS stdin exceeds the input or line limit",
            )
            .into());
        }
        remaining_input -= read as u64;
        if line.last() == Some(&b'\n') {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
        }
        let value = std::str::from_utf8(&line)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if value.is_empty() {
            continue;
        }
        if value.bytes().any(|byte| byte.is_ascii_control()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "control byte in LFS stdin operand",
            )
            .into());
        }
        // Keep operand bytes exact. Trimming would turn malformed input into
        // a different revision; empty lines and CRLF are framing, not operands.
        let retained = (std::mem::size_of::<String>() + value.len()) as u64;
        remaining_inventory = remaining_inventory.checked_sub(retained).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "LFS stdin exceeds the inventory limit",
            )
        })?;
        values.push(value.to_owned());
    }
}

#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;
