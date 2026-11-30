use super::*;

fn head_repository_key(number: u64) -> String {
    format!("collaboration/v1/pulls/{number:016x}/head-repository")
}

pub(super) fn store_head_repository(
    context: &Transaction<'_>,
    number: u64,
    repository: uuid::Uuid,
) -> crate::cells::Result<()> {
    context.put_document(&head_repository_key(number), &repository)
}

pub(in crate::cells::repository) fn head_repository(
    context: &Transaction<'_>,
    number: u64,
) -> crate::cells::Result<Option<uuid::Uuid>> {
    context.document(&head_repository_key(number))
}

pub(super) fn insert_pull_statement(record: &PullRecord) -> crate::cells::Result<SqlStatement> {
    Ok(statement(
        "INSERT INTO repository_pulls(number, create_request_id, author_issuer, author_subject, author_name, title, body, state, base_ref, base_oid, head_ref, head_oid, label_ids, assignees, pending_merge, completed_merge, version, created_at_ms, updated_at_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        vec![
            integer(record.number)?,
            SqlValue::Blob(record.create_submission_id.to_vec()),
            SqlValue::Text(record.author.attribution.issuer.clone()),
            SqlValue::Text(record.author.attribution.subject.clone()),
            SqlValue::Text(record.author.attribution.name.clone()),
            SqlValue::Text(record.title.clone()),
            SqlValue::Text(record.body.clone()),
            SqlValue::Integer(i64::from(record.state.code())),
            SqlValue::Text(record.base_ref.clone()),
            SqlValue::Text(record.base_oid.clone()),
            SqlValue::Text(record.head_ref.clone()),
            SqlValue::Text(record.head_oid.clone()),
            SqlValue::Blob(encode_label_ids(&record.label_ids)?),
            SqlValue::Blob(assignments::encode(&record.assignees)?),
            optional_record(&record.merge_pending)?,
            optional_record(&record.merge)?,
            integer(record.version)?,
            integer(record.created_at_ms)?,
            integer(record.updated_at_ms)?,
        ],
    ))
}

pub(super) fn update_pull_row(
    context: &Transaction<'_>,
    record: &PullRecord,
    expected: u64,
) -> crate::cells::Result<()> {
    let result = context.sql(&SqlBatch { statements: vec![statement("UPDATE repository_pulls SET title = ?, body = ?, state = ?, label_ids = ?, assignees = ?, pending_merge = ?, completed_merge = ?, version = ?, updated_at_ms = ? WHERE number = ? AND version = ?", vec![SqlValue::Text(record.title.clone()), SqlValue::Text(record.body.clone()), SqlValue::Integer(i64::from(record.state.code())), SqlValue::Blob(encode_label_ids(&record.label_ids)?), SqlValue::Blob(assignments::encode(&record.assignees)?), optional_record(&record.merge_pending)?, optional_record(&record.merge)?, integer(record.version)?, integer(record.updated_at_ms)?, integer(record.number)?, integer(expected)?])] })?;
    if result[0].rows_affected != 1 {
        return Err(crate::cells::Error::Invalid(
            "repository pull update lost its transaction",
        ));
    }
    Ok(())
}

fn optional_record(value: &Option<PullMerge>) -> crate::cells::Result<SqlValue> {
    match value {
        Some(value) => {
            let mut encoder = RecordEncoder::new(128 * 1024)
                .map_err(|_| crate::cells::Error::Invalid("repository pull value is too large"))?;
            StoredPullMerge::from(value)
                .encode(&mut encoder)
                .map_err(|_| crate::cells::Error::Invalid("repository pull value is too large"))?;
            Ok(SqlValue::Blob(encoder.finish()))
        }
        None => Ok(SqlValue::Null),
    }
}

pub(super) fn decode_optional_record(
    context: &Transaction<'_>,
    pull: u64,
    value: &SqlValue,
) -> crate::cells::Result<Option<PullMerge>> {
    match value {
        SqlValue::Null => Ok(None),
        SqlValue::Blob(bytes) => {
            let mut decoder = RecordDecoder::new(bytes, 128 * 1024)
                .map_err(|_| crate::cells::Error::Invalid("repository pull value is invalid"))?;
            let value = StoredPullMerge::decode(&mut decoder)
                .map_err(|_| crate::cells::Error::Invalid("repository pull value is invalid"))?;
            decoder
                .finish()
                .map_err(|_| crate::cells::Error::Invalid("repository pull value is invalid"))?;
            Ok(Some(merge::owned(context, pull, value)?))
        }
        _ => Err(crate::cells::Error::Invalid(
            "repository pull value is invalid",
        )),
    }
}

fn pull_select() -> &'static str {
    "SELECT number, create_request_id, author_issuer, author_subject, author_name, title, body, state, base_ref, base_oid, head_ref, head_oid, label_ids, assignees, pending_merge, completed_merge, version, created_at_ms, updated_at_ms FROM repository_pulls WHERE number = ?"
}

pub(in crate::cells::repository) fn load_pull(
    context: &Transaction<'_>,
    number: u64,
) -> crate::cells::Result<Option<PullRecord>> {
    let result = context.sql(&SqlBatch { statements: vec![statement(pull_select(), vec![integer(number)?]), statement("SELECT r.number, r.author_issuer, r.author_subject, r.author_name, r.state, r.commit_oid, d.authority, d.authority_key, EXISTS(SELECT 1 FROM repository_pull_review_dismissals x WHERE x.pull_number=d.pull_number AND x.review_number=d.review_number) FROM repository_pull_actor_decisions d LEFT JOIN repository_pull_reviews r ON r.pull_number=d.pull_number AND r.number=d.review_number WHERE d.pull_number = ? AND d.active = 1 ORDER BY r.number", vec![integer(number)?])] })?;
    result[0]
        .rows
        .first()
        .map(|row| pull_from_rows(context, row, &result[1].rows))
        .transpose()
}

pub(super) fn load_pull_query(
    context: &Transaction<'_>,
    number: u64,
) -> crate::cells::Result<Option<PullRecord>> {
    let result = context.sql(&SqlBatch { statements: vec![statement(pull_select(), vec![integer(number)?]), statement("SELECT r.number, r.author_issuer, r.author_subject, r.author_name, r.state, r.commit_oid, d.authority, d.authority_key, EXISTS(SELECT 1 FROM repository_pull_review_dismissals x WHERE x.pull_number=d.pull_number AND x.review_number=d.review_number) FROM repository_pull_actor_decisions d LEFT JOIN repository_pull_reviews r ON r.pull_number=d.pull_number AND r.number=d.review_number WHERE d.pull_number = ? AND d.active = 1 ORDER BY r.number", vec![integer(number)?])] })?;
    result[0]
        .rows
        .first()
        .map(|row| pull_from_rows(context, row, &result[1].rows))
        .transpose()
}

fn pull_from_rows(
    context: &Transaction<'_>,
    row: &[SqlValue],
    decisions: &[Vec<SqlValue>],
) -> crate::cells::Result<PullRecord> {
    let submission = <[u8; 16]>::try_from(result_blob(row, 1)?)
        .map_err(|_| crate::cells::Error::Invalid("repository pull submission ID is invalid"))?;
    let number = result_u64_from_row(row, 0)?;
    let comparisons = if decisions.is_empty() {
        Default::default()
    } else {
        review_comparisons(context, number)?
    };
    let review_decisions = decisions
        .iter()
        .map(|decision| {
            let review = result_u64_from_row(decision, 0)?;
            let state = ReviewState::from_code(result_u64_from_row(decision, 4)?)?;
            if state == ReviewState::Commented || result_u64_from_row(decision, 8)? != 0 {
                return Err(crate::cells::Error::Invalid(
                    "Comment-only or dismissed review cannot own a current decision",
                ));
            }
            Ok(PullReviewDecision {
                review,
                author: {
                    let actor = actors::load(
                        context,
                        &actors::ActorAddress::Resource {
                            target: collaboration::Target::PullReview {
                                pull: number,
                                number: review,
                            },
                        },
                        &author_from_row(decision, 1)?,
                    )?;
                    let authority: crate::auth::ActorAuthority =
                        serde_json::from_slice(result_blob(decision, 6)?)?;
                    if actor.authority != authority
                        || actors::identity(authority)?.as_slice() != result_blob(decision, 7)?
                    {
                        return Err(crate::cells::Error::Invalid(
                            "Review decision ownership is inconsistent",
                        ));
                    }
                    actor
                },
                state,
                commit_oid: result_text(decision, 5)?,
                comparison: comparisons.get(&review).cloned(),
            })
        })
        .collect::<crate::cells::Result<Vec<_>>>()?;
    Ok(PullRecord {
        draft: readiness::load(context, number)? == PullReadiness::Draft,
        number,
        create_submission_id: submission,
        author: actors::load(
            context,
            &actors::ActorAddress::Resource {
                target: collaboration::Target::Pull { number },
            },
            &author_from_row(row, 2)?,
        )?,
        title: result_text(row, 5)?,
        body: result_text(row, 6)?,
        state: PullState::from_code(result_u64_from_row(row, 7)?)?,
        base_ref: result_text(row, 8)?,
        base_oid: result_text(row, 9)?,
        retargeted_base: base::snapshot(context, number)?,
        head_ref: result_text(row, 10)?,
        head_repository: head_repository(context, number)?,
        head_oid: result_text(row, 11)?,
        label_ids: decode_label_ids(result_blob(row, 12)?)?,
        assignees: assignments::decode(result_blob(row, 13)?)?,
        merge_pending: decode_optional_record(context, number, &row[14])?,
        merge: decode_optional_record(context, number, &row[15])?,
        review_decisions,
        version: result_u64_from_row(row, 16)?,
        created_at_ms: result_u64_from_row(row, 17)?,
        updated_at_ms: result_u64_from_row(row, 18)?,
    })
}

fn review_comparisons_key(pull: u64) -> String {
    format!("collaboration/v1/pulls/{pull:016x}/approved-comparisons")
}

fn review_comparisons(
    context: &Transaction<'_>,
    pull: u64,
) -> crate::cells::Result<std::collections::BTreeMap<u64, ReviewComparison>> {
    Ok(context
        .document(&review_comparisons_key(pull))?
        .unwrap_or_default())
}

pub(super) fn save_review_comparison(
    context: &Transaction<'_>,
    pull: &PullRecord,
    record: &PullReviewRecord,
    comparison: ReviewComparison,
) -> crate::cells::Result<()> {
    validate_oid(&comparison.base_oid)?;
    let mut comparisons = std::collections::BTreeMap::new();
    // Only the current decision for each eligible account can satisfy policy.
    // Drop superseded and dismissed comparison proofs during the next approval.
    comparisons.extend(pull.review_decisions.iter().filter_map(|decision| {
        if same_author(&decision.author, &record.author) {
            return None;
        }
        Some((decision.review, decision.comparison.clone()?))
    }));
    comparisons.insert(record.number, comparison);
    context.put_document(&review_comparisons_key(pull.number), &comparisons)
}

pub(super) fn author_from_row(
    row: &[SqlValue],
    start: usize,
) -> crate::cells::Result<RepositoryAuthor> {
    Ok(RepositoryAuthor {
        issuer: result_text(row, start)?,
        subject: result_text(row, start + 1)?,
        name: result_text(row, start + 2)?,
    })
}

pub(super) fn next_child_number(
    context: &Transaction<'_>,
    table: &str,
    pull: u64,
) -> crate::cells::Result<u64> {
    let sql = format!(
        "INSERT INTO {table}(pull_number, last) VALUES (?, 1) ON CONFLICT(pull_number) DO UPDATE SET last = last + 1 WHERE last < 9007199254740991"
    );
    let select = format!("SELECT last FROM {table} WHERE pull_number = ?");
    let result = context.sql(&SqlBatch {
        statements: vec![
            statement(&sql, vec![integer(pull)?]),
            statement(&select, vec![integer(pull)?]),
        ],
    })?;
    if result[0].rows_affected != 1 {
        return Err(crate::cells::Error::Invalid(
            "repository pull child numbering is exhausted",
        ));
    }
    result_u64(&result, 1, 0)
}

pub(super) fn pull_child_digest(
    domain: &[u8],
    pull: u64,
    author: &RepositoryActor,
    body: &str,
    state: Option<u8>,
    oid: Option<&str>,
) -> crate::cells::Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(domain);
    hasher.update(&pull.to_be_bytes());
    actors::hash(&mut hasher, author.authority)?;
    hash_text(&mut hasher, body);
    if let Some(state) = state {
        hasher.update(&[state]);
    }
    if let Some(oid) = oid {
        hash_text(&mut hasher, oid);
    }
    Ok(hasher.finalize())
}
pub(super) fn next_version(value: u64) -> crate::cells::Result<u64> {
    value
        .checked_add(1)
        .filter(|value| *value < MAX_NUMBER)
        .ok_or(crate::cells::Error::Invalid(
            "repository pull version is exhausted",
        ))
}
pub(super) fn encode_record<T: StoredRecord>(value: &T) -> crate::cells::Result<Vec<u8>> {
    let mut encoder = RecordEncoder::new(128 * 1024)
        .map_err(|_| crate::cells::Error::Invalid("repository pull value is too large"))?;
    value
        .encode(&mut encoder)
        .map_err(|_| crate::cells::Error::Invalid("repository pull value is too large"))?;
    Ok(encoder.finish())
}
pub(super) fn decode_record<T: StoredRecord>(bytes: &[u8]) -> crate::cells::Result<T> {
    let mut decoder = RecordDecoder::new(bytes, 128 * 1024)
        .map_err(|_| crate::cells::Error::Invalid("repository pull value is invalid"))?;
    let value = T::decode(&mut decoder)
        .map_err(|_| crate::cells::Error::Invalid("repository pull value is invalid"))?;
    decoder
        .finish()
        .map_err(|_| crate::cells::Error::Invalid("repository pull value is invalid"))?;
    Ok(value)
}

pub(super) fn load_comment(
    context: &Transaction<'_>,
    key: PullChildKey,
) -> crate::cells::Result<Option<PullCommentRecord>> {
    let result = context.sql(&SqlBatch { statements: vec![statement("SELECT pull_number, number, author_issuer, author_subject, author_name, body, version, created_at_ms, updated_at_ms FROM repository_pull_comments WHERE pull_number = ? AND number = ?", vec![integer(key.pull)?, integer(key.number)?])] })?;
    result[0]
        .rows
        .first()
        .map(|row| comment_from_row(context, row))
        .transpose()
}
pub(super) fn load_comment_query(
    context: &Transaction<'_>,
    key: PullChildKey,
) -> crate::cells::Result<Option<PullCommentRecord>> {
    validate_number(key.pull)?;
    validate_number(key.number)?;
    let result = context.sql(&SqlBatch { statements: vec![statement("SELECT pull_number, number, author_issuer, author_subject, author_name, body, version, created_at_ms, updated_at_ms FROM repository_pull_comments WHERE pull_number = ? AND number = ?", vec![integer(key.pull)?, integer(key.number)?])] })?;
    result[0]
        .rows
        .first()
        .map(|row| comment_from_row(context, row))
        .transpose()
}
pub(super) fn comment_from_row(
    context: &Transaction<'_>,
    row: &[SqlValue],
) -> crate::cells::Result<PullCommentRecord> {
    Ok(PullCommentRecord {
        pull: result_u64_from_row(row, 0)?,
        number: result_u64_from_row(row, 1)?,
        author: actors::load(
            context,
            &actors::ActorAddress::Resource {
                target: collaboration::Target::PullComment {
                    pull: result_u64_from_row(row, 0)?,
                    number: result_u64_from_row(row, 1)?,
                },
            },
            &author_from_row(row, 2)?,
        )?,
        body: result_text(row, 5)?,
        version: result_u64_from_row(row, 6)?,
        created_at_ms: result_u64_from_row(row, 7)?,
        updated_at_ms: result_u64_from_row(row, 8)?,
    })
}
pub(super) fn load_review(
    context: &Transaction<'_>,
    key: PullChildKey,
) -> crate::cells::Result<Option<PullReviewRecord>> {
    let result = context.sql(&SqlBatch { statements: vec![statement("SELECT pull_number, number, author_issuer, author_subject, author_name, body, state, commit_oid, version, created_at_ms, updated_at_ms FROM repository_pull_reviews WHERE pull_number = ? AND number = ?", vec![integer(key.pull)?, integer(key.number)?])] })?;
    result[0]
        .rows
        .first()
        .map(|row| review_from_row(context, row))
        .transpose()
}
pub(super) fn load_review_query(
    context: &Transaction<'_>,
    key: PullChildKey,
) -> crate::cells::Result<Option<PullReviewRecord>> {
    validate_number(key.pull)?;
    validate_number(key.number)?;
    let result = context.sql(&SqlBatch { statements: vec![statement("SELECT pull_number, number, author_issuer, author_subject, author_name, body, state, commit_oid, version, created_at_ms, updated_at_ms FROM repository_pull_reviews WHERE pull_number = ? AND number = ?", vec![integer(key.pull)?, integer(key.number)?])] })?;
    result[0]
        .rows
        .first()
        .map(|row| review_from_row(context, row))
        .transpose()
}
pub(super) fn review_from_row(
    context: &Transaction<'_>,
    row: &[SqlValue],
) -> crate::cells::Result<PullReviewRecord> {
    Ok(PullReviewRecord {
        pull: result_u64_from_row(row, 0)?,
        number: result_u64_from_row(row, 1)?,
        author: actors::load(
            context,
            &actors::ActorAddress::Resource {
                target: collaboration::Target::PullReview {
                    pull: result_u64_from_row(row, 0)?,
                    number: result_u64_from_row(row, 1)?,
                },
            },
            &author_from_row(row, 2)?,
        )?,
        body: result_text(row, 5)?,
        state: ReviewState::from_code(result_u64_from_row(row, 6)?)?,
        commit_oid: result_text(row, 7)?,
        version: result_u64_from_row(row, 8)?,
        created_at_ms: result_u64_from_row(row, 9)?,
        updated_at_ms: result_u64_from_row(row, 10)?,
    })
}
pub(super) fn list_child_rows(
    context: &Transaction<'_>,
    table: &str,
    input: &PullChildListInput,
    columns: &str,
) -> crate::cells::Result<Vec<Vec<SqlValue>>> {
    validate_number(input.pull)?;
    validate_list(input.before, input.limit)?;
    let upper = input.before.map_or(MAX_NUMBER, |value| value - 1);
    let sql = format!(
        "SELECT pull_number, number, {columns} FROM {table} WHERE pull_number = ? AND number <= ? ORDER BY number DESC LIMIT ?"
    );
    let result = context.sql(&SqlBatch {
        statements: vec![statement(
            &sql,
            vec![
                integer(input.pull)?,
                integer(upper)?,
                SqlValue::Integer(i64::from(input.limit)),
            ],
        )],
    })?;
    Ok(result[0].rows.clone())
}
pub(super) fn bounded_child_page<T: Serialize>(
    items: Vec<T>,
    requested: u8,
    number: impl Fn(&T) -> u64,
) -> crate::cells::Result<(Vec<T>, Option<u64>)> {
    let total = items.len();
    let mut used =
        4 + br#"{"items":["#.len() + br#"],"next":"#.len() + MAX_NUMBER.to_string().len() + 1;
    let mut kept = Vec::with_capacity(total);
    for item in items {
        let encoded = serde_json::to_vec(&item)
            .map_err(|_| crate::cells::Error::Invalid("repository pull child is invalid"))?;
        let separator = usize::from(!kept.is_empty());
        if used
            .checked_add(separator + encoded.len())
            .is_none_or(|size| size > MAX_PAGE_BYTES)
        {
            break;
        }
        used += separator + encoded.len();
        kept.push(item);
    }
    if kept.is_empty() && total != 0 {
        return Err(crate::cells::Error::Invalid(
            "repository pull child exceeds the page limit",
        ));
    }
    let next = (kept.len() < total || total == usize::from(requested))
        .then(|| kept.last().map(&number))
        .flatten();
    Ok((kept, next))
}

pub(in crate::cells::repository) fn initialize_decisions(
    context: &Transaction<'_>,
) -> crate::cells::Result<()> {
    context.install_schema(include_str!("decisions.sql"))
}

pub(in crate::cells::repository) fn prepare_decision(
    context: &Transaction<'_>,
    pull: u64,
    review: u64,
    actor: &RepositoryActor,
) -> crate::cells::Result<()> {
    actors::validate(actor)?;
    let record = load_review(
        context,
        PullChildKey {
            pull,
            number: review,
        },
    )?
    .ok_or(crate::cells::Error::SchemaUnavailable)?;
    if record.author != *actor || record.state == ReviewState::Commented {
        return Err(crate::cells::Error::Invalid(
            "Review decision must match its exact bound review",
        ));
    }
    let active = !decision_dismissed(context, pull, review)?;
    let key = actors::identity(actor.authority)?;
    let authority = serde_json::to_vec(&actor.authority)?;
    let rows = context.query("SELECT authority,review_number,active FROM repository_pull_actor_decisions WHERE pull_number=? AND authority_key=?",&[integer(pull)?,SqlValue::Blob(key.to_vec())])?;
    if let Some(row) = rows.rows.first() {
        if result_blob(row, 0)? != authority {
            return Err(crate::cells::Error::Invalid(
                "Review decision authority key conflicts",
            ));
        }
        let current = result_u64_from_row(row, 1)?;
        if current > review
            || current == review && result_u64_from_row(row, 2)? == u64::from(active)
        {
            return Ok(());
        }
    }
    // Keep retirement at the latest review, so folding another provider alias
    // cannot resurrect an older approval after the latest decision was dismissed.
    // The provider tuple table remains immutable preparation input.
    context.query("INSERT INTO repository_pull_actor_decisions(pull_number,authority_key,authority,review_number,active) VALUES (?,?,?,?,?) ON CONFLICT(pull_number,authority_key) DO UPDATE SET review_number=excluded.review_number,active=excluded.active",&[integer(pull)?,SqlValue::Blob(key.to_vec()),SqlValue::Blob(authority),integer(review)?,SqlValue::Integer(i64::from(active))])?;
    Ok(())
}

pub(in crate::cells::repository) fn decision_ready(
    context: &Transaction<'_>,
    pull: u64,
    review: u64,
    authority: crate::auth::ActorAuthority,
) -> crate::cells::Result<bool> {
    validate_number(pull)?;
    validate_number(review)?;
    let original = load_review(
        context,
        PullChildKey {
            pull,
            number: review,
        },
    )?
    .ok_or(crate::cells::Error::SchemaUnavailable)?;
    if original.author.authority != authority || original.state == ReviewState::Commented {
        return Ok(false);
    }
    let key = actors::identity(authority)?;
    let rows = context.query("SELECT authority,review_number,active FROM repository_pull_actor_decisions WHERE pull_number=? AND authority_key=?",&[integer(pull)?,SqlValue::Blob(key.to_vec())])?;
    let Some(row) = rows.rows.first() else {
        return Ok(false);
    };
    if result_blob(row, 0)? != serde_json::to_vec(&authority)? {
        return Ok(false);
    }
    let current = result_u64_from_row(row, 1)?;
    let active = result_u64_from_row(row, 2)?;
    if current < review
        || active > 1
        || (active == 1) == decision_dismissed(context, pull, current)?
    {
        return Ok(false);
    }
    let record = load_review(
        context,
        PullChildKey {
            pull,
            number: current,
        },
    )?
    .ok_or(crate::cells::Error::SchemaUnavailable)?;
    Ok(record.author.authority == authority && record.state != ReviewState::Commented)
}

fn decision_dismissed(
    context: &Transaction<'_>,
    pull: u64,
    review: u64,
) -> crate::cells::Result<bool> {
    let rows = context.query("SELECT version FROM repository_pull_review_dismissals WHERE pull_number=? AND review_number=?",&[integer(pull)?,integer(review)?])?;
    if let Some(row) = rows.rows.first() {
        validate_number(result_u64_from_row(row, 0)?)?;
        return Ok(true);
    }
    Ok(false)
}
