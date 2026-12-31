//! The `multipart/form-data` uploads that Twine and NuGet send.

use std::collections::BTreeMap;

use bytes::Bytes;

use super::ProtocolError;

pub(super) struct ParsedMultipart {
    pub(super) fields: BTreeMap<String, Vec<String>>,
    pub(super) file: Option<(String, Bytes)>,
}

impl ParsedMultipart {
    pub(super) fn first_text(&self, name: &str) -> Option<&str> {
        self.fields
            .get(name)
            .and_then(|vals| vals.first())
            .map(String::as_str)
    }
}

pub(super) fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some(rest) = trimmed
            .strip_prefix("boundary=")
            .or_else(|| trimmed.strip_prefix("BOUNDARY="))
        {
            let cleaned = rest.trim().trim_matches('"');
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

/// The file part shares the upload's buffer rather than copying it.
pub(super) fn parse_multipart(
    raw: &Bytes,
    boundary: &str,
) -> Result<ParsedMultipart, ProtocolError> {
    let marker = format!("--{boundary}").into_bytes();
    let mut pos = find_subslice(raw, &marker, 0)
        .ok_or_else(|| ProtocolError::bad_request("multipart boundary not found in body"))?;
    let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut file: Option<(String, Bytes)> = None;

    while pos + marker.len() < raw.len() {
        pos += marker.len();
        if raw[pos..].starts_with(b"--") {
            break;
        }
        if raw[pos..].starts_with(b"\r\n") {
            pos += 2;
        } else if raw[pos..].starts_with(b"\n") {
            pos += 1;
        } else {
            return Err(ProtocolError::bad_request(
                "malformed multipart boundary line",
            ));
        }
        let Some(hdr_end_rel) = find_subslice(&raw[pos..], b"\r\n\r\n", 0) else {
            return Err(ProtocolError::bad_request(
                "malformed multipart part headers",
            ));
        };
        let hdr_bytes = &raw[pos..pos + hdr_end_rel];
        let body_start = pos + hdr_end_rel + 4;
        let Some(next_boundary_rel) = find_subslice(&raw[body_start..], &marker, 0) else {
            return Err(ProtocolError::bad_request("unterminated multipart part"));
        };
        let mut body_end = body_start + next_boundary_rel;
        if body_end >= body_start + 2 && &raw[body_end - 2..body_end] == b"\r\n" {
            body_end -= 2;
        } else if body_end > body_start && raw[body_end - 1] == b'\n' {
            body_end -= 1;
        }
        let hdr_str = std::str::from_utf8(hdr_bytes)
            .map_err(|_| ProtocolError::bad_request("invalid UTF-8 in multipart headers"))?;
        let (field_name, filename) = parse_content_disposition(hdr_str)?;
        if let Some(fname) = filename {
            if field_name == "content" || file.is_none() {
                file = Some((fname, raw.slice(body_start..body_end)));
            }
        } else if let Ok(text) = std::str::from_utf8(&raw[body_start..body_end]) {
            fields.entry(field_name).or_default().push(text.to_owned());
        }
        pos = body_start + next_boundary_rel;
    }

    Ok(ParsedMultipart { fields, file })
}

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < start + needle.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|rel| start + rel)
}

fn parse_content_disposition(hdrs: &str) -> Result<(String, Option<String>), ProtocolError> {
    let mut name = None;
    let mut filename = None;
    for line in hdrs.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.starts_with("content-disposition:") {
            continue;
        }
        for param in line.split(';') {
            let p = param.trim();
            if let Some(val) = p.strip_prefix("name=") {
                name = Some(val.trim().trim_matches('"').to_owned());
            } else if let Some(val) = p.strip_prefix("filename=") {
                filename = Some(val.trim().trim_matches('"').to_owned());
            }
        }
    }
    let name = name.ok_or_else(|| ProtocolError::bad_request("multipart part missing name"))?;
    Ok((name, filename))
}
