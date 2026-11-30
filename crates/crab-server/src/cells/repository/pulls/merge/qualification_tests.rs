use super::*;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct MergeQualificationSnapshot {
    pub payload_digest: Vec<u8>,
    pub merge_record: Vec<u8>,
    pub pending_merge: Option<Vec<u8>>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct MergeQualificationInput {
    pub pull: u64,
    pub request: [u8; 16],
    pub digest: [u8; 32],
}

fn snapshot(
    context: &Transaction<'_>,
    pull: u64,
    request: [u8; 16],
) -> crate::cells::Result<MergeQualificationSnapshot> {
    validate_number(pull)?;
    let result=context.query(
        "SELECT s.payload_digest,s.merge_record,p.pending_merge FROM repository_pull_merge_submissions s JOIN repository_pulls p ON p.number=s.pull_number WHERE s.pull_number=? AND s.request_id=?",
        &[integer(pull)?,SqlValue::Blob(request.to_vec())],
    )?;
    let row = result.rows.first().ok_or(crate::cells::Error::Invalid(
        "Qualification reservation does not exist",
    ))?;
    let pending_merge = match row.get(2) {
        Some(SqlValue::Null) => None,
        Some(SqlValue::Blob(bytes)) => Some(bytes.clone()),
        _ => {
            return Err(crate::cells::Error::Invalid(
                "Qualification pending record is invalid",
            ));
        }
    };
    Ok(MergeQualificationSnapshot {
        payload_digest: result_blob(row, 0)?.to_vec(),
        merge_record: result_blob(row, 1)?.to_vec(),
        pending_merge,
    })
}

pub(crate) struct QualifyLegacyMergeReservation;
impl Mutation for QualifyLegacyMergeReservation {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 66619;
    type Input = MergeQualificationInput;
    type Output = MergeQualificationSnapshot;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        snapshot(context, input.pull, input.request)?;
        context.query("UPDATE repository_pull_merge_submissions SET payload_digest=? WHERE pull_number=? AND request_id=?",
            &[SqlValue::Blob(input.digest.to_vec()),integer(input.pull)?,SqlValue::Blob(input.request.to_vec())])?;
        Ok(MutationResult::Success(snapshot(
            context,
            input.pull,
            input.request,
        )?))
    }
}

pub(crate) struct ReadMergeQualification;
impl Read for ReadMergeQualification {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 66619;
    type Input = PullSubmissionKey;
    type Output = MergeQualificationSnapshot;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        snapshot(
            context,
            input.pull.ok_or(crate::cells::Error::Invalid(
                "Qualification requires exact pull",
            ))?,
            input.submission_id,
        )
    }
}

// Independent tagged-format fixture: production must never use this digest to
// reinterpret an old reservation as permission for another Git publication.
pub(crate) fn legacy_merge_digest(pull: u64, merge: &PullMerge) -> crate::cells::Result<[u8; 32]> {
    if !merge.bypass_rulesets.is_empty() || merge.tested_candidate {
        return Err(crate::cells::Error::Invalid(
            "Qualification requires ordinary untested merge",
        ));
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"crab.repository.pull-merge-submission.v1\0");
    hasher.update(&pull.to_be_bytes());
    hash_text(&mut hasher, &merge.author.attribution.issuer);
    hash_text(&mut hasher, &merge.author.attribution.subject);
    hasher.update(&[match merge.method {
        MergeMethod::FastForward => 0,
        MergeMethod::MergeCommit => 1,
        MergeMethod::Squash => 2,
        MergeMethod::Rebase => 3,
    }]);
    hasher.update(&merge.pull_version.to_be_bytes());
    for value in [
        &merge.base_oid,
        &merge.head_oid,
        &merge.commit_oid,
        &merge.message,
    ] {
        hash_text(&mut hasher, value);
    }
    if let Some(plan) = &merge.publication_plan {
        hash_text(&mut hasher, plan);
    }
    Ok(*hasher.finalize().as_bytes())
}
