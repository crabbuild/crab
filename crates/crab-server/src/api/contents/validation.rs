use super::*;

pub(super) fn validate_input(input: &ChangeInput) -> Result<FileEdit, Error> {
    validate_branch(input.branch())?;
    let path = validate_path(input.path_hex())?;
    if input
        .content()
        .is_some_and(|content| content.len() > MAX_CONTENT_BYTES)
    {
        return Err(Error::Input("File content must be 900 KiB or smaller"));
    }
    validate_message(input.message())?;
    parse_oid(
        input.expected_head(),
        "Expected head must be a full SHA-1 commit ID",
    )?;
    Ok(FileEdit {
        path,
        track_lfs: false,
        expected: expected_blob(input.expected_blob())?,
        content: input.content().map(|text| text.as_bytes().to_vec()),
    })
}

pub(super) fn validate_branch(branch: &str) -> Result<(), Error> {
    if !branch.starts_with("refs/heads/") || crab_git::validate_push_refname(branch).is_err() {
        return Err(Error::Input("Select an existing branch"));
    }
    Ok(())
}

pub(super) fn publication_branch(source: &str, new_branch: Option<&str>) -> Result<String, Error> {
    let Some(name) = new_branch else {
        return Ok(source.to_owned());
    };
    let branch = crate::api::branches::branch_ref(name).map_err(Error::Input)?;
    if branch == source {
        return Err(Error::Input(
            "New branch must differ from the source branch",
        ));
    }
    Ok(branch)
}

pub(super) fn visibility_base(
    source: &str,
    destination: &str,
    expected: ObjectId,
) -> Option<(String, ObjectId)> {
    // A new destination has no old OID for its absent-ref comparison. Carry the
    // exact source separately so visibility validation can reuse its proven closure.
    (destination != source).then(|| (source.to_owned(), expected))
}

pub(super) fn validate_path(path_hex: &str) -> Result<crab_remote_git::GitPath, Error> {
    if path_hex.is_empty()
        || !path_hex.is_ascii()
        || !path_hex.len().is_multiple_of(2)
        || path_hex.len() > MAX_PATH_BYTES * 2
    {
        return Err(Error::Input("Enter a valid repository path"));
    }
    let bytes = (0..path_hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&path_hex[index..index + 2], 16))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| Error::Input("Enter a valid repository path"))?;
    let path = crab_remote_git::GitPath::new(bytes)?;
    if path.is_root()
        || path.components().any(|part| {
            matches!(part, b"." | b"..") || part.eq_ignore_ascii_case(b".git") || part.len() > 255
        })
    {
        return Err(Error::Input("Enter a valid repository path"));
    }
    Ok(path)
}

pub(super) struct FileEdit {
    pub(super) path: crab_remote_git::GitPath,
    pub(super) expected: Option<ObjectId>,
    pub(super) content: Option<Vec<u8>>,
    pub(super) track_lfs: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum EditIdentity {
    // Preserve existing upload digests for exact replay of create-only requests.
    Create(String, u64, [u8; 32]),
    Change(String, String, Option<(u64, [u8; 32])>),
    // A literal pointer with the same bytes does not request tracking rules.
    Lfs {
        path: String,
        expected: Option<String>,
        oid: [u8; 32],
        size: u64,
    },
}

pub(super) struct ValidatedUpload {
    pub(super) edits: Vec<FileEdit>,
    pub(super) paths_hex: Vec<String>,
    pub(super) identities: Vec<EditIdentity>,
}

fn expected_blob(value: Option<&str>) -> Result<Option<ObjectId>, Error> {
    value
        .map(|oid| parse_oid(oid, "Expected blob must be a full SHA-1 object ID"))
        .transpose()
}

pub(super) fn validate_upload(
    files: &[UploadFileInput],
    store: &crab_storage::Store,
) -> Result<ValidatedUpload, Error> {
    if files.is_empty() || files.len() > MAX_UPLOAD_FILES {
        return Err(Error::Input("Select 1–1,000 files to upload"));
    }
    let mut total = 0usize;
    let mut paths = crab_remote::objects::TreeEdits::default();
    let mut edits = Vec::with_capacity(files.len());
    let mut paths_hex = Vec::with_capacity(files.len());
    let mut identities = Vec::with_capacity(files.len());
    for file in files {
        let path = validate_path(&file.path_hex)?;
        let expected = expected_blob(file.expected_blob.as_deref())?;
        paths
            .insert(&path, None)
            .map_err(|_| Error::Input("Uploaded file paths cannot overlap"))?;
        let raw_path = file.path_hex.to_ascii_lowercase();
        let content = if let Some(lfs) = &file.lfs {
            if file.content.is_some() || file.content_base64.is_some() {
                return Err(Error::Input("Use one content encoding per file"));
            }
            if path
                .components()
                .any(|part| part.eq_ignore_ascii_case(b".gitattributes"))
            {
                return Err(Error::Input(
                    ".gitattributes must remain a regular Git file",
                ));
            }
            let pointer = lfs.pointer(store)?;
            identities.push(EditIdentity::Lfs {
                path: raw_path.clone(),
                expected: expected.map(|oid| oid.to_string()),
                oid: pointer.oid,
                size: pointer.size,
            });
            Some(pointer.serialize())
        } else {
            let content = match (&file.content, &file.content_base64) {
                (Some(_), Some(_)) => {
                    return Err(Error::Input("Use one content encoding per file"));
                }
                (Some(text), None) => Some(text.as_bytes().to_vec()),
                (None, Some(data)) => Some(
                    base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .map_err(|_| Error::Input("Uploaded file content must be valid base64"))?,
                ),
                (None, None) => None,
            };
            let length = content.as_ref().map_or(0, Vec::len);
            if length > MAX_CONTENT_BYTES {
                return Err(Error::Input(
                    "Each uploaded file must be 900 KiB or smaller",
                ));
            }
            total = total
                .checked_add(length)
                .filter(|total| *total <= MAX_UPLOAD_BYTES)
                .ok_or(Error::Input("Uploaded files must total 4 MiB or smaller"))?;
            let replacement = content
                .as_ref()
                .map(|bytes| (bytes.len() as u64, *blake3::hash(bytes).as_bytes()));
            identities.push(match (expected, replacement) {
                (Some(oid), replacement) => {
                    EditIdentity::Change(raw_path.clone(), oid.to_string(), replacement)
                }
                (None, Some((length, digest))) => {
                    EditIdentity::Create(raw_path.clone(), length, digest)
                }
                (None, None) => return Err(Error::Input("New files require content")),
            });
            content
        };
        edits.push(FileEdit {
            path,
            expected,
            content,
            track_lfs: file.lfs.is_some(),
        });
        paths_hex.push(raw_path);
    }
    Ok(ValidatedUpload {
        edits,
        paths_hex,
        identities,
    })
}

pub(super) fn parse_oid(value: &str, message: &'static str) -> Result<ObjectId, Error> {
    ObjectId::from_hex(value.as_bytes())
        .ok()
        .filter(|oid| oid.kind() == gix_hash::Kind::Sha1 && !oid.is_null())
        .ok_or(Error::Input(message))
}
