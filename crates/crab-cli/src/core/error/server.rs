use crab_types::error::ErrorCategory;

/// Failures at the hosted CLI boundary. Only locally constructed messages are printable.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("{0}")]
    Input(&'static str),
    #[error("{0}")]
    Access(&'static str),
    #[error("Crab Server returned HTTP {0}. {1}")]
    Rejected(u16, &'static str),
    #[error("Cannot reach Crab Server over HTTPS. Check the host and certificate trust.")]
    Transport(#[from] reqwest::Error),
    #[error("Invalid Crab Server response")]
    Decode(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    Git(&'static str),
    #[error("Repository operation outcome unknown. {observation} Inspect {url} before retrying.")]
    Unknown {
        url: String,
        observation: &'static str,
        #[source]
        source: Box<Self>,
    },
    #[error("Label copy stopped after {} confirmed writes. Inspect the destination before retrying. {source}", completed.len())]
    LabelBatch {
        completed: Vec<String>,
        failed: String,
        #[source]
        source: Box<Self>,
    },
    #[error(
        "Merged at {oid}, but branch cleanup was not confirmed. Retry only cleanup with the same pull request and head. {source}"
    )]
    Merged {
        oid: String,
        #[source]
        source: Box<Self>,
    },
    #[error(
        "Created {url}. Check the source remote and branch before retrying publication. {source}"
    )]
    Publication {
        url: String,
        #[source]
        source: Box<Self>,
    },
    #[error("Created {url}, but cloning failed. Retry with crab repo clone {target}")]
    Partial {
        url: String,
        target: String,
        #[source]
        source: Box<Self>,
    },
    #[error("Local I/O failed while accessing Crab Server credentials or Git")]
    Io(#[from] std::io::Error),
    #[error(
        "Cannot access protected Crab Server logins. Check home directory permissions and the encryption key."
    )]
    Store(#[from] crab_auth::error::AuthError),
}

impl ServerError {
    pub(crate) fn classification(&self) -> (u8, &'static str, ErrorCategory) {
        match self {
            Self::Input(_) => (6, "CRAB-E0050", ErrorCategory::Config),
            Self::Access(_) | Self::Store(_) => (7, "CRAB-E0042", ErrorCategory::Permanent),
            Self::Transport(_) | Self::Unknown { .. } => {
                (5, "CRAB-E0001", ErrorCategory::Transport)
            }
            Self::Decode(_) | Self::Invalid(_) => (8, "CRAB-E0051", ErrorCategory::Config),
            Self::Rejected(409, _)
            | Self::Merged { .. }
            | Self::LabelBatch { .. }
            | Self::Publication { .. }
            | Self::Partial { .. } => (3, "CRAB-E0088", ErrorCategory::Conflict),
            Self::Rejected(404, _) => (1, "CRAB-E0030", ErrorCategory::Permanent),
            Self::Rejected(..) | Self::Git(_) => (1, "CRAB-E0140", ErrorCategory::Permanent),
            Self::Io(_) => (1, "CRAB-E0070", ErrorCategory::Permanent),
        }
    }

    pub(crate) fn details(&self) -> serde_json::Value {
        match self {
            Self::Rejected(status, _) => serde_json::json!({"status":status}),
            Self::Unknown {
                url, observation, ..
            } => {
                serde_json::json!({"outcome":"unknown","url":url,"observation":observation,"automaticRetry":false})
            }
            Self::LabelBatch {
                completed, failed, ..
            } => serde_json::json!({"completed":completed,"stoppedAt":failed}),
            Self::Merged { oid, .. } => {
                serde_json::json!({"outcome":"merged","mergeOid":oid,"cleanup":"unconfirmed"})
            }
            Self::Publication { url, .. } => {
                serde_json::json!({"outcome":"created","url":url,"publication":"unconfirmed","automaticRetry":false})
            }
            Self::Partial { url, target, .. } => {
                serde_json::json!({"outcome":"created","url":url,"retry":["crab","repo","clone",target]})
            }
            _ => serde_json::Value::Null,
        }
    }
}
