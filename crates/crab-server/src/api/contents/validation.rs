use super::*;

pub(super) fn validate_input(input: &ChangeInput) -> Result<crab_remote_git::GitPath, Error> {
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
    if let Some(expected_blob) = input.expected_blob() {
        parse_oid(
            expected_blob,
            "Expected blob must be a full SHA-1 object ID",
        )?;
    }
    Ok(path)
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

#[derive(Default)]
pub(super) struct UploadTree {
    pub(super) content: Option<Vec<u8>>,
    pub(super) children: BTreeMap<Vec<u8>, UploadTree>,
}

pub(super) struct ValidatedUpload {
    pub(super) tree: UploadTree,
    pub(super) paths_hex: Vec<String>,
    pub(super) identities: Vec<(String, u64, [u8; 32])>,
}

pub(super) fn validate_upload(files: &[UploadFileInput]) -> Result<ValidatedUpload, Error> {
    if files.is_empty() || files.len() > MAX_UPLOAD_FILES {
        return Err(Error::Input("Select 1–100 files to upload"));
    }
    let mut total = 0usize;
    let mut tree = UploadTree::default();
    let mut paths_hex = Vec::with_capacity(files.len());
    let mut identities = Vec::with_capacity(files.len());
    for file in files {
        let path = validate_path(&file.path_hex)?;
        let content = base64::engine::general_purpose::STANDARD
            .decode(&file.content_base64)
            .map_err(|_| Error::Input("Uploaded file content must be valid base64"))?;
        if content.len() > MAX_CONTENT_BYTES {
            return Err(Error::Input(
                "Each uploaded file must be 900 KiB or smaller",
            ));
        }
        total = total
            .checked_add(content.len())
            .filter(|total| *total <= MAX_UPLOAD_BYTES)
            .ok_or(Error::Input("Uploaded files must total 4 MiB or smaller"))?;
        let mut node = &mut tree;
        for component in path.components() {
            if node.content.is_some() {
                return Err(Error::Input("Uploaded file paths cannot overlap"));
            }
            node = node.children.entry(component.to_vec()).or_default();
        }
        if node.content.is_some() || !node.children.is_empty() {
            return Err(Error::Input("Uploaded file paths cannot overlap"));
        }
        identities.push((
            file.path_hex.to_ascii_lowercase(),
            content.len() as u64,
            *blake3::hash(&content).as_bytes(),
        ));
        node.content = Some(content);
        paths_hex.push(file.path_hex.to_ascii_lowercase());
    }
    Ok(ValidatedUpload {
        tree,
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
