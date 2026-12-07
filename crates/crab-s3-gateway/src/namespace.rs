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
mod tests {
    use super::*;

    #[test]
    fn encoded_branch_slash_is_decoded_once() {
        let address = object_address("feature%2Fdata/a%2Fb").unwrap();
        assert_eq!(address.reference, "refs/heads/feature/data");
        assert_eq!(address.path.as_bytes(), b"a%2Fb");
    }

    #[test]
    fn ancestry_and_lossy_paths_are_rejected() {
        for key in ["main/a//b", "main/a/../b", "main/.git/config", "main/"] {
            assert!(object_address(key).is_err(), "{key}");
        }
        for key in ["main~/a", "main^/a", "main@{1}/a"] {
            assert!(object_address(key).is_err(), "{key}");
        }
    }

    #[test]
    fn directory_markers_preserve_the_validated_object_address() {
        let address = directory_marker_address("main/path/to/table/")
            .unwrap()
            .unwrap();
        assert_eq!(address.reference, "refs/heads/main");
        assert_eq!(address.path.as_bytes(), b"path/to/table");
    }

    #[test]
    fn invalid_directory_markers_are_rejected() {
        for key in ["main/", "main/path//"] {
            assert!(directory_marker_address(key).is_err(), "{key}");
        }
    }

    #[test]
    fn ordinary_keys_are_not_directory_markers() {
        assert_eq!(directory_marker_address("main/path").unwrap(), None);
    }

    #[test]
    fn listing_rejects_paths_outside_the_object_namespace() {
        for prefix in ["main/a//", "main/../", "main/.git/", "main/a\0"] {
            assert!(listing_reference(prefix).is_err(), "{prefix:?}");
        }
        assert!(listing_reference("main/prefix/").is_ok());
        assert!(listing_reference("main/prefix/part").is_ok());
    }

    #[test]
    fn legacy_tree_paths_are_only_listed_when_they_are_readable_keys() {
        for path in [
            b"prefix/.git/config".as_slice(),
            b"prefix/../escape".as_slice(),
            b"prefix/a//b".as_slice(),
            b"prefix/\xff".as_slice(),
        ] {
            assert!(!listable_path(path), "{path:?}");
        }
        for path in [b"prefix/file".as_slice(), b"prefix/directory/".as_slice()] {
            assert!(listable_path(path), "{path:?}");
        }
    }
}
