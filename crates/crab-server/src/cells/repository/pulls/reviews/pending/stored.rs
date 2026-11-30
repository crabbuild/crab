use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Comment {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    can_post_locked: bool,
    author: RepositoryAuthor,
    pull: u64,
    submission_id: [u8; 16],
    body: String,
    suggested_text: Option<String>,
    base_oid: String,
    head_oid: String,
    path: Vec<u8>,
    old_blob_oid: Option<String>,
    new_blob_oid: Option<String>,
    side: review_threads::PullReviewThreadSide,
    start_line: u64,
    end_line: u64,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredDraft {
    version: Option<Uuid>,
    comments: Vec<Comment>,
    digest: Option<String>,
}

impl From<&Draft> for StoredDraft {
    fn from(draft: &Draft) -> Self {
        Self {
            version: draft.version,
            digest: draft.digest.clone(),
            comments: draft
                .comments
                .iter()
                .map(|comment| Comment {
                    author: comment.author.attribution.clone(),
                    can_post_locked: comment.can_post_locked.clone(),
                    pull: comment.pull.clone(),
                    submission_id: comment.submission_id.clone(),
                    body: comment.body.clone(),
                    suggested_text: comment.suggested_text.clone(),
                    base_oid: comment.base_oid.clone(),
                    head_oid: comment.head_oid.clone(),
                    path: comment.path.clone(),
                    old_blob_oid: comment.old_blob_oid.clone(),
                    new_blob_oid: comment.new_blob_oid.clone(),
                    side: comment.side.clone(),
                    start_line: comment.start_line.clone(),
                    end_line: comment.end_line.clone(),
                })
                .collect(),
        }
    }
}

pub(super) fn load(
    context: &Transaction<'_>,
    path: &str,
    authority: crate::auth::ActorAuthority,
) -> Result<Draft> {
    let raw = context
        .document::<StoredDraft>(path)?
        .ok_or(Error::SchemaUnavailable)?;
    authority.validate().map_err(Error::Invalid)?;
    for comment in &raw.comments {
        validate_author(&comment.author)?;
    }
    Ok(Draft {
        version: raw.version,
        digest: raw.digest,
        comments: raw
            .comments
            .into_iter()
            .map(|comment| review_threads::CreatePullReviewThreadInput {
                author: RepositoryActor {
                    authority,
                    attribution: comment.author,
                },
                can_post_locked: comment.can_post_locked,
                pull: comment.pull,
                submission_id: comment.submission_id,
                body: comment.body,
                suggested_text: comment.suggested_text,
                base_oid: comment.base_oid,
                head_oid: comment.head_oid,
                path: comment.path,
                old_blob_oid: comment.old_blob_oid,
                new_blob_oid: comment.new_blob_oid,
                side: comment.side,
                start_line: comment.start_line,
                end_line: comment.end_line,
            })
            .collect(),
    })
}

pub(super) fn store(context: &Transaction<'_>, path: &str, draft: &Draft) -> Result<()> {
    context.put_document(path, &StoredDraft::from(draft))
}
pub(super) fn size(draft: &Draft) -> Result<usize> {
    Ok(serde_json::to_vec(&StoredDraft::from(draft))?.len())
}
