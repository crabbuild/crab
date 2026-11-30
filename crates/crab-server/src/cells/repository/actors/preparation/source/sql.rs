use super::*;
use crate::cells::repository::actors::{AttributionTarget, marker_authority};

pub(super) fn tables(kind: SourceKind) -> &'static [&'static str] {
    match kind {
        SourceKind::TransferFrames => &["repository_issue_transfer_frames"],
        SourceKind::ProjectHistory => &["planning_history"],
        SourceKind::AuthorityBindings => &["repository_actor_authorities"],
        SourceKind::Issue => &["repository_issues"],
        SourceKind::IssueComment => &["repository_issue_comments"],
        SourceKind::Pull => &["repository_pulls"],
        SourceKind::PullComment => &["repository_pull_comments"],
        SourceKind::Review => &["repository_pull_reviews"],
        SourceKind::ReviewDecision => &["repository_pull_review_decisions"],
        SourceKind::ReviewDismissal => &["repository_pull_review_dismissals"],
        SourceKind::Thread => &["repository_pull_review_threads"],
        SourceKind::Reply => &["repository_pull_review_replies"],
        SourceKind::CheckRun => &["repository_check_run_versions"],
        SourceKind::CommitStatus => &["repository_commit_statuses"],
        SourceKind::Release => &["repository_releases"],
        SourceKind::ReleaseAsset => &["repository_release_assets"],
        SourceKind::Merge => &["repository_pull_merge_submissions"],
        SourceKind::SqlReceipts => &[
            "repository_label_submissions",
            "repository_issue_submissions",
            "repository_comment_submissions",
            "repository_check_create_submissions",
            "repository_check_update_submissions",
            "repository_pull_submissions",
            "repository_pull_comment_submissions",
            "repository_pull_review_submissions",
            "repository_pull_review_thread_submissions",
            "repository_pull_review_reply_submissions",
            "repository_release_submissions",
            "repository_release_asset_submissions",
        ],
        _ => &[],
    }
}

fn text(row: &BTreeMap<String, SqlValue>, name: &str) -> Result<String> {
    match row.get(name) {
        Some(SqlValue::Text(value)) => Ok(value.clone()),
        _ => Err(Error::Invalid("Retained actor text field is invalid")),
    }
}

fn number(row: &BTreeMap<String, SqlValue>, name: &str) -> Result<u64> {
    match row.get(name) {
        Some(SqlValue::Integer(value)) => {
            u64::try_from(*value).map_err(|_| Error::Invalid("Retained actor number is invalid"))
        }
        _ => Err(Error::Invalid("Retained actor number is invalid")),
    }
}

fn attribution(row: &BTreeMap<String, SqlValue>) -> Result<RepositoryAuthor> {
    let actor = RepositoryAuthor {
        issuer: text(row, "author_issuer")?,
        subject: text(row, "author_subject")?,
        name: text(row, "author_name")?,
    };
    crate::cells::repository::validate_author(&actor)?;
    Ok(actor)
}

fn digest(value: &SqlValue) -> Result<String> {
    let SqlValue::Blob(value) = value else {
        return Err(Error::Invalid("Retained receipt digest is invalid"));
    };
    let bytes: [u8; 32] = value
        .as_slice()
        .try_into()
        .map_err(|_| Error::Invalid("Retained receipt digest is invalid"))?;
    Ok(blake3::Hash::from_bytes(bytes).to_hex().to_string())
}

pub(super) fn entries(
    context: &Transaction<'_>,
    kind: SourceKind,
    table: &str,
    row: &BTreeMap<String, SqlValue>,
    key: &str,
) -> Result<Vec<Entry>> {
    if kind == SourceKind::TransferFrames {
        let request = match row.get("transfer") {
            Some(SqlValue::Blob(id)) => Uuid::from_slice(id).map_err(Error::sdk)?,
            _ => return Err(Error::Invalid("Transfer frame request is invalid")),
        };
        let ordinal = number(row, "ordinal")?;
        let payload = match row.get("payload") {
            Some(SqlValue::Blob(bytes)) => bytes,
            _ => return Err(Error::Invalid("Transfer frame payload is invalid")),
        };
        let frame: crate::cells::repository::issues::transfer::Frame =
            serde_json::from_slice(payload)?;
        let job = context
            .document::<serde_json::Value>(&format!(
                "collaboration/v1/issue-transfers/staged/{request}"
            ))?
            .ok_or(Error::Invalid("Transfer frame has no original staging job"))?;
        let source: crate::cells::repository::issues::transfer::Source = serde_json::from_value(
            job.get("source")
                .cloned()
                .ok_or(Error::Invalid("Transfer staging source is missing"))?,
        )?;
        if frame.source != source || text(row, "position")? != frame.records.address() {
            return Err(Error::Invalid(
                "Transfer frame disagrees with its staging source",
            ));
        }
        frame.records.validate(source)?;
        if job
            .get("publication")
            .and_then(|value| value.get("state"))
            .and_then(serde_json::Value::as_str)
            == Some("published")
        {
            let digest = digest(row.get("digest").ok_or(Error::SchemaUnavailable)?)?;
            return Ok(vec![Entry {
                address: SourceAddress::Receipt {
                    family: kind,
                    key: format!("{table}:{key}"),
                },
                evidence: Evidence::OpaqueReceipt { digest },
                authority: None,
            }]);
        }
        if row.get("digest") != Some(&SqlValue::Blob(blake3::hash(payload).as_bytes().to_vec())) {
            return Err(Error::Invalid(
                "Pending transfer frame has an invalid original commitment",
            ));
        }
        let mut entries = Vec::new();
        for (field, witness) in
            crate::cells::repository::issues::transfer::owners::witnesses(&frame)?
        {
            let address = ActorAddress::TransferRecord {
                request,
                ordinal,
                field,
            };
            match witness {
                crate::cells::repository::issues::transfer::owners::Witness::Recorded(
                    attribution,
                ) => entries.push(actor_entry(context, address, attribution)?),
                crate::cells::repository::issues::transfer::owners::Witness::Marker(marker) => {
                    entries.push(Entry {
                        authority: if optional_authority(context, &address)?.is_some() {
                            Some(marker_authority(context, &address, marker)?)
                        } else {
                            None
                        },
                        address: SourceAddress::Actor { address },
                        evidence: Evidence::Hashed {
                            algorithm: HashKind::Reaction,
                            digest: blake3::Hash::from_bytes(marker).to_hex().to_string(),
                        },
                    })
                }
            }
        }
        return Ok(entries);
    }
    if kind == SourceKind::ProjectHistory {
        let event: crate::cells::planning::Event = serde_json::from_str(&text(row, "data")?)?;
        let project = Uuid::parse_str(&text(row, "project")?).map_err(Error::sdk)?;
        if event.project != project || event.version != number(row, "version")? {
            return Err(Error::Invalid(
                "Retained project event disagrees with its key",
            ));
        }
        let crate::cells::planning::Actor::Repository { author } = event.actor else {
            return Err(Error::Invalid(
                "Repository planning history has an organization actor",
            ));
        };
        return Ok(vec![actor_entry(
            context,
            ActorAddress::ProjectHistory {
                project,
                version: event.version,
            },
            author,
        )?]);
    }
    if kind == SourceKind::AuthorityBindings {
        let key = text(row, "address")?;
        let address: ActorAddress = serde_json::from_str(&key)?;
        if address.key()? != key {
            return Err(Error::Invalid("Companion address encoding is invalid"));
        }
        coverage::check(context, &address)?;
        return Ok(Vec::new());
    }
    if kind == SourceKind::SqlReceipts {
        let digest = digest(
            row.get("payload_digest")
                .ok_or(Error::Invalid("Retained submission digest is missing"))?,
        )?;
        return Ok(vec![Entry {
            address: SourceAddress::Receipt {
                family: kind,
                key: format!("{table}:{key}"),
            },
            evidence: Evidence::OpaqueReceipt { digest },
            authority: None,
        }]);
    }
    if kind == SourceKind::Merge {
        let bytes = match row.get("merge_record") {
            Some(SqlValue::Blob(bytes)) => bytes,
            _ => return Err(Error::Invalid("Retained merge snapshot is invalid")),
        };
        return Ok(vec![merge_entry(
            context,
            number(row, "pull_number")?,
            bytes,
        )?]);
    }
    if kind == SourceKind::ReviewDismissal {
        let pull = number(row, "pull_number")?;
        let review = number(row, "review_number")?;
        let owner = context.query("SELECT author_issuer,author_subject,author_name FROM repository_pull_reviews WHERE pull_number=? AND number=?", &[SqlValue::Integer(i64::try_from(pull).map_err(Error::sdk)?),SqlValue::Integer(i64::try_from(review).map_err(Error::sdk)?)])?;
        let source = owner
            .rows
            .first()
            .ok_or(Error::Invalid("Dismissal review source is missing"))?;
        return Ok(vec![
            actor_entry(
                context,
                ActorAddress::Resource {
                    target: Target::PullReview {
                        pull,
                        number: review,
                    },
                },
                RepositoryAuthor {
                    issuer: crate::cells::repository::result_text(source, 0)?,
                    subject: crate::cells::repository::result_text(source, 1)?,
                    name: crate::cells::repository::result_text(source, 2)?,
                },
            )?,
            actor_entry(
                context,
                ActorAddress::Attribution {
                    target: AttributionTarget::ReviewDismisser { pull, review },
                },
                RepositoryAuthor {
                    issuer: text(row, "actor_issuer")?,
                    subject: text(row, "actor_subject")?,
                    name: text(row, "actor_name")?,
                },
            )?,
        ]);
    }
    if kind == SourceKind::ReleaseAsset {
        let request = match row.get("request_id") {
            Some(SqlValue::Blob(id)) => Uuid::from_slice(id).map_err(Error::sdk)?,
            _ => return Err(Error::Invalid("Release asset actor request is invalid")),
        };
        return Ok(vec![actor_entry(
            context,
            ActorAddress::ReleaseAsset {
                release: number(row, "release_number")?,
                request,
            },
            RepositoryAuthor {
                issuer: text(row, "uploader_issuer")?,
                subject: text(row, "uploader_subject")?,
                name: text(row, "uploader_name")?,
            },
        )?]);
    }
    let address = match kind {
        SourceKind::Issue => ActorAddress::Resource {
            target: Target::Issue {
                number: number(row, "number")?,
            },
        },
        SourceKind::IssueComment => ActorAddress::Resource {
            target: Target::IssueComment {
                issue: number(row, "issue_number")?,
                number: number(row, "number")?,
            },
        },
        SourceKind::Pull => ActorAddress::Resource {
            target: Target::Pull {
                number: number(row, "number")?,
            },
        },
        SourceKind::PullComment => ActorAddress::Resource {
            target: Target::PullComment {
                pull: number(row, "pull_number")?,
                number: number(row, "number")?,
            },
        },
        SourceKind::ReviewDecision => ActorAddress::Resource {
            target: Target::PullReview {
                pull: number(row, "pull_number")?,
                number: number(row, "review_number")?,
            },
        },
        SourceKind::Review => ActorAddress::Resource {
            target: Target::PullReview {
                pull: number(row, "pull_number")?,
                number: number(row, "number")?,
            },
        },
        SourceKind::Thread => ActorAddress::Resource {
            target: Target::PullThread {
                pull: number(row, "pull_number")?,
                number: number(row, "number")?,
            },
        },
        SourceKind::Reply => ActorAddress::Resource {
            target: Target::PullReply {
                pull: number(row, "pull_number")?,
                thread: number(row, "thread_number")?,
                number: number(row, "number")?,
            },
        },
        SourceKind::CheckRun => ActorAddress::CheckRun {
            number: number(row, "run_number")?,
        },
        SourceKind::CommitStatus => ActorAddress::CommitStatus {
            oid: text(row, "oid")?,
            number: number(row, "number")?,
        },
        SourceKind::Release => ActorAddress::Release {
            number: number(row, "number")?,
        },
        _ => return Err(Error::Invalid("Retained SQL actor family is invalid")),
    };
    let mut entries = vec![actor_entry(context, address, attribution(row)?)?];
    if kind == SourceKind::Thread
        && matches!(row.get("resolved_by_issuer"), Some(SqlValue::Text(_)))
    {
        entries.push(actor_entry(
            context,
            ActorAddress::Attribution {
                target: AttributionTarget::ThreadResolver {
                    pull: number(row, "pull_number")?,
                    thread: number(row, "number")?,
                },
            },
            RepositoryAuthor {
                issuer: text(row, "resolved_by_issuer")?,
                subject: text(row, "resolved_by_subject")?,
                name: text(row, "resolved_by_name")?,
            },
        )?);
    }
    if kind == SourceKind::Pull {
        for name in ["pending_merge", "completed_merge"] {
            if let Some(SqlValue::Blob(bytes)) = row.get(name) {
                entries.push(merge_entry(context, number(row, "number")?, bytes)?);
            }
        }
    }
    Ok(entries)
}

fn merge_entry(context: &Transaction<'_>, pull: u64, bytes: &[u8]) -> Result<Entry> {
    let mut decoder = crate::cells::records::RecordDecoder::new(bytes, 128 * 1024)
        .map_err(|_| Error::Invalid("Retained merge encoding is invalid"))?;
    let raw: serde_json::Value = serde_json::from_slice(
        decoder
            .read_bytes()
            .map_err(|_| Error::Invalid("Retained merge encoding is invalid"))?,
    )?;
    decoder
        .finish()
        .map_err(|_| Error::Invalid("Retained merge encoding is invalid"))?;
    let request: [u8; 16] = serde_json::from_value(
        raw.get("request_id")
            .cloned()
            .ok_or(Error::Invalid("Retained merge request is missing"))?,
    )?;
    let attribution = serde_json::from_value(
        raw.get("author")
            .cloned()
            .ok_or(Error::Invalid("Retained merge actor is missing"))?,
    )?;
    actor_entry(
        context,
        ActorAddress::Merge {
            pull,
            request: Uuid::from_bytes(request),
        },
        attribution,
    )
}
