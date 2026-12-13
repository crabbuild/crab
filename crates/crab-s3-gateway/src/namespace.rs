//! The S3 key grammar for Crab repositories: `<ref>/<path>` below a
//! repository's bucket or prefix, where `<ref>` is a percent-encoded branch,
//! `refs%2Ftags%2F<tag>`, or a 40-digit commit ID.

use percent_encoding::percent_decode_str;

const MAX_KEY_BYTES: usize = 1024;

/// One object key resolved to a Git revision and path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectAddress {
    /// The full ref name or lowercase commit ID the key reads.
    pub reference: String,
    /// The full branch ref when the key names a writable branch.
    pub branch: Option<String>,
    pub path: crab_remote_git::GitPath,
}

/// Why a key falls outside the namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamespaceError {
    MissingReference,
    MissingObject,
    InvalidReference,
    InvalidPath,
}

/// Resolves an object key.
pub fn object_address(key: &str) -> Result<ObjectAddress, NamespaceError> {
    if key.len() > MAX_KEY_BYTES {
        return Err(NamespaceError::InvalidPath);
    }
    let (encoded_ref, path) = key.split_once('/').ok_or(NamespaceError::MissingObject)?;
    if encoded_ref.is_empty() {
        return Err(NamespaceError::MissingReference);
    }
    let reference = percent_decode_str(encoded_ref)
        .decode_utf8()
        .map_err(|_| NamespaceError::InvalidReference)?;
    let (reference, branch) = resolve_reference(&reference)?;
    validate_path(path)?;
    let path = crab_remote_git::GitPath::new(path.as_bytes().to_vec())
        .map_err(|_| NamespaceError::InvalidPath)?;
    Ok(ObjectAddress {
        reference,
        branch,
        path,
    })
}

/// Resolves a folder marker key (one ending in `/`), or `None` for other keys.
pub fn directory_marker_address(key: &str) -> Result<Option<ObjectAddress>, NamespaceError> {
    let Some(path) = key.strip_suffix('/') else {
        return Ok(None);
    };
    if key.len() > MAX_KEY_BYTES {
        return Err(NamespaceError::InvalidPath);
    }
    object_address(path).map(Some)
}

/// Splits a listing prefix into its ref and the path prefix below it, or
/// `None` when the prefix stops above the ref level.
pub fn listing_reference(prefix: &str) -> Result<Option<(String, String)>, NamespaceError> {
    let Some((encoded_ref, path_prefix)) = prefix.split_once('/') else {
        if prefix.is_empty() {
            return Ok(None);
        }
        return Err(NamespaceError::MissingReference);
    };
    if encoded_ref.is_empty() {
        return Err(NamespaceError::MissingReference);
    }
    let reference = percent_decode_str(encoded_ref)
        .decode_utf8()
        .map_err(|_| NamespaceError::InvalidReference)?;
    let (reference, _) = resolve_reference(&reference)?;
    if prefix.len() > MAX_KEY_BYTES {
        return Err(NamespaceError::InvalidPath);
    }
    validate_listing_path_prefix(path_prefix)?;
    Ok(Some((reference, path_prefix.to_owned())))
}

/// Whether a tree path is a key this namespace can address.
pub fn listable_path(path: &[u8]) -> bool {
    let path = path.strip_suffix(b"/").unwrap_or(path);
    std::str::from_utf8(path).is_ok_and(|path| validate_path(path).is_ok())
}

/// Resolves a ref as keys name it: a branch name, `refs/heads/<branch>`,
/// `refs/tags/<tag>`, or a 40-digit commit ID. Returns the full ref name or
/// lowercase commit ID, and the full branch ref when it names a branch.
pub fn resolve_reference(value: &str) -> Result<(String, Option<String>), NamespaceError> {
    if value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok((value.to_ascii_lowercase(), None));
    }
    if let Some(name) = value.strip_prefix("refs/heads/") {
        validate_branch(name)?;
        return Ok((value.to_owned(), Some(value.to_owned())));
    }
    if let Some(name) = value.strip_prefix("refs/tags/") {
        validate_ref(value, name)?;
        return Ok((value.to_owned(), None));
    }
    validate_branch(value)?;
    let reference = format!("refs/heads/{value}");
    Ok((reference.clone(), Some(reference)))
}

fn validate_branch(value: &str) -> Result<(), NamespaceError> {
    let reference = format!("refs/heads/{value}");
    validate_ref(&reference, value)
}

fn validate_ref(reference: &str, name: &str) -> Result<(), NamespaceError> {
    if name.is_empty()
        || name.contains(['~', '^'])
        || name.contains("@{")
        || crab_git::validate_push_refname(reference).is_err()
    {
        return Err(NamespaceError::InvalidReference);
    }
    Ok(())
}

fn validate_path(path: &str) -> Result<(), NamespaceError> {
    if path.is_empty()
        || path.len() > MAX_KEY_BYTES
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains("//")
        || path
            .bytes()
            .any(|byte| byte == 0 || byte.is_ascii_control())
        || path.split('/').any(|component| {
            component.is_empty()
                || component.len() > 255
                || matches!(component, "." | "..")
                || component.eq_ignore_ascii_case(".git")
        })
    {
        return Err(NamespaceError::InvalidPath);
    }
    Ok(())
}

fn validate_listing_path_prefix(path: &str) -> Result<(), NamespaceError> {
    if path.is_empty() {
        return Ok(());
    }
    if path.len() > MAX_KEY_BYTES
        || path.starts_with('/')
        || path.contains("//")
        || path
            .bytes()
            .any(|byte| byte == 0 || byte.is_ascii_control())
    {
        return Err(NamespaceError::InvalidPath);
    }
    let path_without_marker = path.strip_suffix('/').unwrap_or(path);
    if path_without_marker.split('/').any(|component| {
        component.is_empty()
            || component.len() > 255
            || matches!(component, "." | "..")
            || component.eq_ignore_ascii_case(".git")
    }) {
        return Err(NamespaceError::InvalidPath);
    }
    Ok(())
}

#[cfg(test)]
#[path = "namespace_tests.rs"]
mod tests;
