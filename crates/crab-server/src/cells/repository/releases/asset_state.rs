use super::*;
use crate::cells::repository::collaboration::lifecycle::{
    LifecycleStatus, PrepareLifecycleInput, PrepareLifecycleOutcome,
};

const KEY: &str = "repository/releases/assets/v2/preparation";
const FRAME: usize = 8;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Terminal {
    Removed { digest: [u8; 32] },
    Cancelled { digest: Option<[u8; 32]> },
    LegacyUnbound,
}
impl Terminal {
    pub(super) fn matches(&self, digest: &[u8; 32]) -> bool {
        match self {
            Self::Removed { digest: original }
            | Self::Cancelled {
                digest: Some(original),
            } => original == digest,
            Self::Cancelled { digest: None } | Self::LegacyUnbound => true,
        }
    }
}
fn terminal_key(release: u64, id: [u8; 16]) -> String {
    format!(
        "repository/releases/assets/v2/terminal/{release:020}/{}",
        uuid::Uuid::from_bytes(id)
    )
}
pub(super) fn terminal(
    context: &Transaction<'_>,
    release: u64,
    id: [u8; 16],
) -> crate::cells::Result<Option<Terminal>> {
    context.document(&terminal_key(release, id))
}
pub(super) fn seal(
    context: &Transaction<'_>,
    release: u64,
    id: [u8; 16],
    state: Terminal,
) -> crate::cells::Result<()> {
    context.put_document(&terminal_key(release, id), &state)
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Assets,
    Submissions,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum Preparation {
    Ready,
    Migrating {
        phase: Phase,
        after: Option<(u64, [u8; 16])>,
        version: u64,
        copied: u64,
    },
}
fn stored(context: &Transaction<'_>) -> crate::cells::Result<Option<Preparation>> {
    let value = context.document::<Preparation>(KEY)?;
    if let Some(Preparation::Migrating {
        after,
        version,
        copied,
        ..
    }) = &value
    {
        if *version == 0
            || *version > MAX_NUMBER
            || *copied > MAX_NUMBER
            || after
                .is_some_and(|(release, id)| release == 0 || release > MAX_NUMBER || id == [0; 16])
        {
            return Err(crate::cells::Error::Invalid(
                "release asset preparation progress is invalid",
            ));
        }
    }
    Ok(value)
}
pub(in crate::cells::repository) fn initialize(
    context: &Transaction<'_>,
) -> crate::cells::Result<()> {
    context.put_document(KEY, &Preparation::Ready)
}
pub(super) fn ready(context: &Transaction<'_>) -> crate::cells::Result<bool> {
    Ok(matches!(stored(context)?, Some(Preparation::Ready)))
}
pub(super) fn ensure_ready(context: &Transaction<'_>) -> crate::cells::Result<()> {
    if !ready(context)? {
        return Err(crate::cells::Error::SchemaUnavailable);
    }
    Ok(())
}
fn status(context: &Transaction<'_>) -> crate::cells::Result<LifecycleStatus> {
    Ok(match stored(context)? {
        None => LifecycleStatus::Outdated,
        Some(Preparation::Ready) => LifecycleStatus::Ready,
        Some(Preparation::Migrating {
            version, copied, ..
        }) => LifecycleStatus::Migrating { version, copied },
    })
}
pub(crate) struct GetState;
impl Read for GetState {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 485;
    type Input = ();
    type Output = LifecycleStatus;
    fn execute(context: &mut Transaction<'_>, (): ()) -> crate::cells::Result<Self::Output> {
        status(context)
    }
}
pub(crate) struct Prepare;
impl Mutation for Prepare {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 485;
    type Input = PrepareLifecycleInput;
    type Output = PrepareLifecycleOutcome;
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<Self::Output>> {
        let old = stored(context)?;
        let (phase, after, version, copied) = match old {
            Some(Preparation::Ready) => {
                return Ok(MutationResult::Success(PrepareLifecycleOutcome::Applied(
                    LifecycleStatus::Ready,
                )));
            }
            Some(Preparation::Migrating {
                phase,
                after,
                version,
                copied,
            }) => (phase, after, version, copied),
            None => (Phase::Assets, None, 0, 0),
        };
        if input.version != version {
            return Ok(MutationResult::Rejected(PrepareLifecycleOutcome::Conflict(
                status(context)?,
            )));
        }
        let table = match phase {
            Phase::Assets => "repository_release_assets",
            Phase::Submissions => "repository_release_asset_submissions",
        };
        let (number, id) = after.unwrap_or((0, [0; 16]));
        let rows = context.query(&format!("SELECT release_number, request_id FROM {table} WHERE (release_number, request_id) > (?, ?) ORDER BY release_number, request_id LIMIT {FRAME}"), &[integer(number)?, SqlValue::Blob(id.to_vec())])?;
        let mut cursor = after;
        for row in &rows.rows {
            let release = result_u64_from_row(row, 0)?;
            let id = <[u8; 16]>::try_from(result_blob(row, 1)?)
                .map_err(|_| crate::cells::Error::Invalid("release asset request ID is invalid"))?;
            validate_number(release)?;
            if id == [0; 16] {
                return Err(crate::cells::Error::Invalid(
                    "release asset request ID is invalid",
                ));
            }
            prepare_row(context, phase, release, id)?;
            cursor = Some((release, id));
        }
        let version = next_version(version)?;
        let copied = copied
            .checked_add(rows.rows.len() as u64)
            .filter(|value| *value <= MAX_NUMBER)
            .ok_or(crate::cells::Error::Invalid(
                "release asset preparation count is exhausted",
            ))?;
        let state = if rows.rows.len() < FRAME {
            match phase {
                Phase::Assets => Preparation::Migrating {
                    phase: Phase::Submissions,
                    after: None,
                    version,
                    copied,
                },
                Phase::Submissions => Preparation::Ready,
            }
        } else {
            Preparation::Migrating {
                phase,
                after: cursor,
                version,
                copied,
            }
        };
        context.put_document(KEY, &state)?;
        advance_revision(context)?;
        Ok(MutationResult::Success(PrepareLifecycleOutcome::Applied(
            status(context)?,
        )))
    }
}
fn prepare_row(
    context: &Transaction<'_>,
    phase: Phase,
    number: u64,
    id: [u8; 16],
) -> crate::cells::Result<()> {
    let release = load_release_query(context, number)?
        .ok_or(crate::cells::Error::Invalid("release asset has no release"))?;
    let rows = context.query("SELECT payload_digest, expected_version, name, attached FROM repository_release_asset_submissions WHERE release_number = ? AND request_id = ?", &[integer(number)?, SqlValue::Blob(id.to_vec())])?;
    let row = rows.rows.first().ok_or(crate::cells::Error::Invalid(
        "release asset has no submission",
    ))?;
    if terminal(context, number, id)?.is_some() {
        return Err(crate::cells::Error::Invalid(
            "release asset submission overlaps a terminal request",
        ));
    }
    let asset = release.assets.iter().find(|asset| asset.request_id == id);
    if result_u64_from_row(row, 3)? == 0 {
        if phase != Phase::Submissions || asset.is_some() {
            return Err(crate::cells::Error::Invalid(
                "release asset submission is inconsistent",
            ));
        }
        // Old pending rows never captured content identity or the uploader.
        // Seal the ID instead of inventing an exact command from today's state.
        seal(context, number, id, Terminal::LegacyUnbound)?;
        context.query("DELETE FROM repository_release_asset_submissions WHERE release_number = ? AND request_id = ?", &[integer(number)?, SqlValue::Blob(id.to_vec())])?;
        return Ok(());
    }
    let asset = asset.ok_or(crate::cells::Error::Invalid(
        "attached submission has no release asset",
    ))?;
    let reservation = ReleaseAssetReservation {
        release: number,
        request_id: id,
        expected_version: result_u64_from_row(row, 1)?,
        name: asset.name.clone(),
        content_type: asset.content_type.clone(),
        uploader: asset.uploader.clone(),
        size: asset.size,
        sha256: decode_asset_digest(&asset.digest)?,
    };
    validate_reservation(&reservation)?;
    if result_text(row, 2)? != reservation.name {
        return Err(crate::cells::Error::Invalid(
            "release asset name differs from its submission",
        ));
    }
    let expected = match phase {
        Phase::Assets => validation::legacy_asset_reservation_digest(&reservation),
        Phase::Submissions => asset_reservation_digest(&reservation),
    };
    if result_blob(row, 0)? != expected.as_bytes() {
        return Err(crate::cells::Error::Invalid(
            "release asset submission binding is inconsistent",
        ));
    }
    if phase == Phase::Assets {
        context.query("UPDATE repository_release_asset_submissions SET payload_digest = ? WHERE release_number = ? AND request_id = ?", &[SqlValue::Blob(asset_reservation_digest(&reservation).as_bytes().to_vec()), integer(number)?, SqlValue::Blob(id.to_vec())])?;
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Selector {
    Number(u64),
    Tag(String),
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingAsset {
    pub id: [u8; 16],
    pub name: String,
    pub expected_version: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Workspace {
    pub release: ReleaseRecord,
    pub pending: Option<Vec<PendingAsset>>,
}
pub(crate) struct GetWorkspace;
impl Read for GetWorkspace {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 486;
    type Input = Selector;
    type Output = Option<Workspace>;
    fn execute(
        context: &mut Transaction<'_>,
        selector: Selector,
    ) -> crate::cells::Result<Self::Output> {
        let number = match selector {
            Selector::Number(number) => {
                validate_number(number)?;
                Some(number)
            }
            Selector::Tag(tag) => operations::number_by_tag(context, &tag)?,
        };
        let Some(number) = number else {
            return Ok(None);
        };
        let Some(release) = load_release_query(context, number)? else {
            return Ok(None);
        };
        let pending = if ready(context)? {
            let rows = context.query("SELECT request_id, name, expected_version FROM repository_release_asset_submissions WHERE release_number = ? AND attached = 0 ORDER BY request_id LIMIT 97", &[integer(number)?])?;
            if rows.rows.len() + release.assets.len() > MAX_RELEASE_ASSETS {
                return Err(crate::cells::Error::Invalid(
                    "release asset inventory exceeds its bound",
                ));
            }
            Some(
                rows.rows
                    .iter()
                    .map(|row| {
                        Ok(PendingAsset {
                            id: <[u8; 16]>::try_from(result_blob(row, 0)?).map_err(|_| {
                                crate::cells::Error::Invalid("release asset request ID is invalid")
                            })?,
                            name: result_text(row, 1)?,
                            expected_version: result_u64_from_row(row, 2)?,
                        })
                    })
                    .collect::<crate::cells::Result<Vec<_>>>()?,
            )
        } else {
            None
        };
        Ok(Some(Workspace { release, pending }))
    }
}

#[cfg(test)]
pub(in crate::cells::repository) struct Historical;
#[cfg(test)]
impl Mutation for Historical {
    const CLASS: &'static str = super::super::CLASS;
    const ID: u32 = 994;
    type Input = (Vec<ReleaseAssetReservation>, bool);
    type Output = ();
    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<MutationResult<()>> {
        let (reservations, remove_submission) = input;
        let first = reservations
            .first()
            .map(|value| (value.release, value.request_id));
        for reservation in reservations {
            context.query("UPDATE repository_release_asset_submissions SET payload_digest = ? WHERE release_number = ? AND request_id = ?", &[SqlValue::Blob(validation::legacy_asset_reservation_digest(&reservation).as_bytes().to_vec()), integer(reservation.release)?, SqlValue::Blob(reservation.request_id.to_vec())])?;
        }
        if let Some((release, id)) = first.filter(|_| remove_submission) {
            context.query("DELETE FROM repository_release_asset_submissions WHERE release_number = ? AND request_id = ?", &[integer(release)?, SqlValue::Blob(id.to_vec())])?;
        }
        context.delete_document(KEY)?;
        Ok(MutationResult::Success(()))
    }
}
