//! JSON-lines contract for an owned native pointer read session.

use serde::{Deserialize, Serialize};

/// Private paired CLI/desktop protocol version; mismatched runtimes must refuse.
pub const VERSION: u32 = 2;
/// Keeps a complete base64 batch under the existing 16 KiB line admission.
pub const MAX_CLASSIFY_CANDIDATES: usize = 8;

/// Exact verified representation and captured native/literal intent.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Classification {
    pub oid: String,
    pub git_size: u64,
    pub content: ContentKind,
}

/// Captured content authority, established before size gates or hydration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContentKind {
    Git { oid: String },
    Crab,
    Lfs,
}

/// Commands for one file, with at most one query in flight.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Classify {
        candidates_b64: Vec<String>,
    },
    Open {
        pointer_b64: String,
        /// Apply the worktree's prefetch protection before opening this source.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dehydrate_path: Option<String>,
    },
    Range {
        offset: u64,
        length: u32,
    },
    Chunks {
        start: u64,
        limit: u32,
    },
    Cancel,
    Close,
}

/// Acknowledgements emitted after the corresponding native work finishes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    Classified {
        protocol_version: u32,
        remote_url: Option<String>,
        blobs: Vec<Classification>,
    },
    /// Cumulative physical origin-body bytes; queries count range/chunk commands
    /// from one on this pipe. None attributes retained-reader background work.
    ReadProgress {
        query: Option<u64>,
        received_bytes: u64,
    },
    Ready {
        protocol_version: u32,
        content: ContentKind,
        size: u64,
        remote_url: Option<String>,
    },
    Data {
        offset: u64,
        bytes_b64: String,
    },
    Chunks {
        page: crate::file_layout::ChunkPage,
    },
    Cancelled,
    Failed {
        code: String,
        message: String,
    },
    Closed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_reader_requires_explicit_version_and_content_authority() {
        assert!(
            serde_json::from_str::<Response>(r#"{"event":"ready","size":10,"remote_url":null}"#)
                .is_err()
        );
        let ready = Response::Ready {
            protocol_version: VERSION,
            content: ContentKind::Git {
                oid: "a".repeat(40),
            },
            size: 120,
            remote_url: None,
        };
        let encoded = serde_json::to_vec(&ready).unwrap();
        let decoded: Response = serde_json::from_slice(&encoded).unwrap();
        assert!(matches!(
            decoded,
            Response::Ready {
                protocol_version: VERSION,
                content: ContentKind::Git { .. },
                size: 120,
                ..
            }
        ));
    }

    #[test]
    fn maximum_classification_batch_fits_existing_line_admission() {
        // 1023 candidate bytes encode as 1364 base64 bytes, plus bounded JSON framing.
        let request = Request::Classify {
            candidates_b64: vec!["a".repeat(1364); MAX_CLASSIFY_CANDIDATES],
        };
        assert!(serde_json::to_vec(&request).unwrap().len() + 1 < 16 * 1024);
    }
}
