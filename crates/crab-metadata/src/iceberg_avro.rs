//! Bounded Iceberg manifest decoding shared by commit verification and GC.

use std::io::Read;

use apache_avro::{Schema, from_avro_datum, types::Value};

const MAX_RECORDS: usize = 100_000;

/// An Avro framing, decoding, or record validation error.
pub type ParseResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

// Read the container framing here so file, record, and expanded block limits
// apply before handing engine-supplied records to Avro's value decoder.
/// Visit an Avro object container with cumulative record and decoded-byte limits.
pub fn visit(
    bytes: &[u8],
    byte_limit: usize,
    mut record: impl FnMut(Value) -> ParseResult<()>,
) -> ParseResult<()> {
    visit_with_schema(bytes, byte_limit, |_, value| record(value))
}

/// Visit bounded Avro records along with their writer schema for Iceberg field IDs.
pub fn visit_with_schema(
    mut bytes: &[u8],
    byte_limit: usize,
    mut record: impl FnMut(&Schema, Value) -> ParseResult<()>,
) -> ParseResult<()> {
    bytes = bytes
        .strip_prefix(b"Obj\x01")
        .ok_or("Missing Avro container header")?;
    let Value::Map(mut header) = from_avro_datum(&Schema::map(Schema::Bytes), &mut bytes, None)?
    else {
        return Err("Invalid Avro container header".into());
    };
    let Some(Value::Bytes(schema)) = header.remove("avro.schema") else {
        return Err("Avro container has no schema".into());
    };
    let schema = Schema::parse_str(std::str::from_utf8(&schema)?)?;
    let codec = match header.get("avro.codec") {
        None => b"null".as_slice(),
        Some(Value::Bytes(codec)) => codec.as_slice(),
        _ => return Err("Invalid Avro codec".into()),
    };
    let mut sync = [0; 16];
    bytes.read_exact(&mut sync)?;
    let mut records = 0;
    let mut expanded = 0;
    while !bytes.is_empty() {
        let count = long(&mut bytes)?;
        let size = long(&mut bytes)?;
        if count == 0 || count > MAX_RECORDS - records {
            return Err("Avro record limit exceeded".into());
        }
        let (encoded, rest) = bytes.split_at_checked(size).ok_or("Truncated Avro block")?;
        bytes = rest
            .strip_prefix(&sync)
            .ok_or("Invalid Avro block marker")?;
        let block = decode_block(codec, encoded, byte_limit - expanded)?;
        expanded += block.len();
        let mut remaining = block.as_slice();
        for _ in 0..count {
            let value = from_avro_datum(&schema, &mut remaining, None)?;
            record(&schema, value)?;
        }
        if !remaining.is_empty() {
            return Err("Unexpected bytes after Avro records".into());
        }
        records += count;
    }
    Ok(())
}

fn long(bytes: &mut &[u8]) -> ParseResult<usize> {
    match from_avro_datum(&Schema::Long, bytes, None)? {
        Value::Long(value) => Ok(usize::try_from(value)?),
        _ => Err("Invalid Avro block length".into()),
    }
}

fn decode_block(codec: &[u8], input: &[u8], limit: usize) -> ParseResult<Vec<u8>> {
    let bounded = |reader: &mut dyn Read| -> ParseResult<Vec<u8>> {
        let mut output = Vec::new();
        reader.take(limit as u64 + 1).read_to_end(&mut output)?;
        Ok(output)
    };
    let output = match codec {
        b"null" if input.len() <= limit => input.to_vec(),
        b"deflate" => bounded(&mut flate2::read::DeflateDecoder::new(input))?,
        b"zstandard" => {
            let mut decoder = zstd::stream::read::Decoder::new(input)?;
            decoder.window_log_max(25)?;
            bounded(&mut decoder)?
        }
        b"snappy" => {
            let (body, checksum) = input
                .split_at_checked(input.len().saturating_sub(4))
                .ok_or("Invalid Snappy framing")?;
            if checksum.len() != 4 || snap::raw::decompress_len(body)? > limit {
                return Err("Invalid or oversized Snappy block".into());
            }
            let output = snap::raw::Decoder::new().decompress_vec(body)?;
            let mut crc = flate2::Crc::new();
            crc.update(&output);
            if crc.sum().to_be_bytes() != checksum {
                return Err("Invalid Snappy checksum".into());
            }
            output
        }
        _ => return Err("Unsupported or oversized Avro block".into()),
    };
    if output.len() > limit {
        return Err("Avro decompression limit exceeded".into());
    }
    Ok(output)
}
