use bytes::Bytes;
use crab_storage::{Store, StoreLayout};
use serde::{Deserialize, Serialize};

use crate::error::{MetadataError, Result};
use crate::validation::{corrupt_object, validate_content_hash, validate_sha1};

/// Maximum encoded first-page size. A larger page waits for complete path state.
pub const MAX_FIRST_PAGE_BYTES: u64 = 1024 * 1024;

/// Last-change attribution of one commit's listed root rows, before path state.
///
/// Attribution depends only on the commit and each row's path, so a reader may
/// serve these commits only after its own listing of that commit equals `entries`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstPage {
    version: u32,
    commit: String,
    entries: Vec<FirstPageEntry>,
    commits: Vec<FirstPageCommit>,
}

/// One listed root row and the index of its last change in the page's commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstPageEntry {
    /// Exact repository path bytes.
    #[serde(with = "base64_bytes")]
    pub path: Vec<u8>,
    /// Hex object ID of the listed entry.
    pub oid: String,
    /// Raw Git mode of the listed entry.
    pub mode: u32,
    /// Position of this row's last change in [`FirstPage::commits`].
    pub commit: usize,
}

/// Exact commit metadata served as a row's last change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstPageCommit {
    /// Hex commit object ID.
    pub oid: String,
    /// Exact author name bytes.
    #[serde(with = "base64_bytes")]
    pub author: Vec<u8>,
    /// Author timestamp in Unix seconds.
    pub author_seconds: i64,
    /// Exact first commit-message line bytes.
    #[serde(with = "base64_bytes")]
    pub message: Vec<u8>,
}

impl FirstPage {
    /// Bind attributed rows to the commit whose root they list.
    pub fn new(
        commit: String,
        entries: Vec<FirstPageEntry>,
        commits: Vec<FirstPageCommit>,
    ) -> Result<Self> {
        let value = Self {
            version: 1,
            commit,
            entries,
            commits,
        };
        value.validate()?;
        Ok(value)
    }

    /// Return the hex commit whose root these rows list.
    #[must_use]
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// Return the listed rows in canonical Git order.
    #[must_use]
    pub fn entries(&self) -> &[FirstPageEntry] {
        &self.entries
    }

    /// Return the distinct last changes the rows refer to.
    #[must_use]
    pub fn commits(&self) -> &[FirstPageCommit] {
        &self.commits
    }

    /// Encode a bounded page; a larger page is never published.
    pub fn encode(&self) -> Result<Bytes> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)
            .map_err(|source| MetadataError::BrowseIndexRecord { source })?;
        if bytes.len() as u64 > MAX_FIRST_PAGE_BYTES {
            return Err(corrupt("first page exceeds byte limit"));
        }
        Ok(bytes.into())
    }

    /// Decode only a supported bounded page whose rows name existing commits.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() as u64 > MAX_FIRST_PAGE_BYTES {
            return Err(corrupt("first page exceeds byte limit"));
        }
        let value: Self = serde_json::from_slice(bytes)
            .map_err(|source| MetadataError::BrowseIndexRecord { source })?;
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err(corrupt("unsupported first page version"));
        }
        validate_sha1(&self.commit, "page commit", "browse first page")?;
        for entry in &self.entries {
            validate_sha1(&entry.oid, "entry object", "browse first page")?;
            if entry.commit >= self.commits.len() {
                return Err(corrupt("first page entry names a missing commit"));
            }
        }
        for commit in &self.commits {
            validate_sha1(&commit.oid, "last change", "browse first page")?;
        }
        Ok(())
    }
}

/// Store a page under its content identity before any record names it.
pub async fn store_first_page(layout: &StoreLayout<Store>, page: &FirstPage) -> Result<String> {
    let bytes = page.encode()?;
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let path = layout.bulk_manifest_path("first-page", &hash);
    crate::derived_index::upload(layout.store(), &path, &hash, &bytes).await?;
    Ok(hash)
}

/// Load the verified page a browse-index record names.
pub async fn load_first_page(layout: &StoreLayout<Store>, hash: &str) -> Result<FirstPage> {
    validate_content_hash(hash, "first page", "browse first page")?;
    let expected = blake3::Hash::from_hex(hash).map_err(|_| corrupt("invalid first page hash"))?;
    let bytes = layout
        .store()
        .verify_bounded(
            &layout.bulk_manifest_path("first-page", hash),
            expected.as_bytes(),
            MAX_FIRST_PAGE_BYTES,
        )
        .await?;
    FirstPage::decode(&bytes)
}

fn corrupt(reason: &str) -> MetadataError {
    corrupt_object("browse first page", reason)
}

// Paths, author names and messages are arbitrary Git bytes. Readers compare
// paths exactly, so a lossy text form could answer a different row.
mod base64_bytes {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(deserializer)?)
            .map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> FirstPage {
        FirstPage::new(
            "a".repeat(40),
            vec![
                FirstPageEntry {
                    path: b"README".to_vec(),
                    oid: "b".repeat(40),
                    mode: 0o100644,
                    commit: 0,
                },
                FirstPageEntry {
                    path: vec![0xff, b'x'],
                    oid: "c".repeat(40),
                    mode: 0o040000,
                    commit: 0,
                },
            ],
            vec![FirstPageCommit {
                oid: "a".repeat(40),
                author: vec![0xc3, 0x28],
                author_seconds: -1,
                message: b"first line".to_vec(),
            }],
        )
        .unwrap()
    }

    #[test]
    fn first_page_round_trips_exact_bytes() {
        let page = page();
        assert_eq!(FirstPage::decode(&page.encode().unwrap()).unwrap(), page);
    }

    #[test]
    fn malformed_first_pages_are_rejected() {
        let valid = serde_json::to_value(page()).unwrap();
        let mut cases = Vec::new();
        for (pointer, value) in [
            ("/version", serde_json::json!(2)),
            ("/commit", serde_json::json!("../invalid")),
            ("/entries/0/oid", serde_json::json!("short")),
            ("/entries/0/commit", serde_json::json!(1)),
            ("/entries/0/path", serde_json::json!("not base64!")),
            ("/commits/0/oid", serde_json::json!("z".repeat(40))),
        ] {
            let mut case = valid.clone();
            *case.pointer_mut(pointer).unwrap() = value;
            cases.push(case);
        }
        let mut unknown = valid.clone();
        unknown["state_digest"] = serde_json::json!("1".repeat(64));
        cases.push(unknown);
        assert!(
            cases
                .iter()
                .all(|case| FirstPage::decode(&serde_json::to_vec(case).unwrap()).is_err())
        );
        assert!(FirstPage::decode(&vec![b' '; MAX_FIRST_PAGE_BYTES as usize + 1]).is_err());
    }
}
