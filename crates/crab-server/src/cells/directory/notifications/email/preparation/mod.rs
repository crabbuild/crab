use super::*;
use serde_json::Value;

const KEY: &str = "notifications/v4/email/preparation";
const PREFIX: &str = "notifications/v1/email/preference/";
const LEGACY: &str = "notifications/v2/email/consents/";
const CANONICAL: &str = "notifications/v3/email/consents/";
const JOBS: &str = "notifications/v1/email/jobs/";
const FRAME: usize = 8;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Summary {
    pub records: u64,
    pub digest: String,
}
fn seed(source: &str) -> Summary {
    Summary {
        records: 0,
        digest: blake3::hash(source.as_bytes()).to_hex().to_string(),
    }
}
impl Summary {
    fn absorb(
        &mut self,
        row: &Row,
        canonical: Option<String>,
        consent: &Option<Consent>,
    ) -> Result<()> {
        self.digest = blake3::hash(&serde_json::to_vec(&(
            &self.digest,
            row.account,
            &row.preference,
            &row.legacy,
            row.has_jobs,
            canonical,
            consent,
        ))?)
        .to_hex()
        .to_string();
        self.records = self
            .records
            .checked_add(1)
            .filter(|count| *count <= super::super::MAX_VERSION)
            .ok_or(Error::SchemaUnavailable)?;
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub source: Option<String>,
    pub client: Option<String>,
    pub revision: u64,
    pub fresh: bool,
    pub complete: bool,
    pub verifying: bool,
    pub after: Option<Uuid>,
    pub captured: Summary,
    pub verified: Summary,
}
fn fresh() -> State {
    State {
        source: None,
        client: None,
        revision: 0,
        fresh: true,
        complete: true,
        verifying: false,
        after: None,
        captured: Summary::default(),
        verified: Summary::default(),
    }
}
fn empty() -> State {
    State {
        fresh: false,
        complete: false,
        ..fresh()
    }
}
fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn state(context: &Transaction<'_>) -> Result<State> {
    let value = context.document::<State>(KEY)?.unwrap_or_else(empty);
    if value.fresh {
        if value != fresh() {
            return Err(Error::SchemaUnavailable);
        }
    } else if let Some(source) = &value.source {
        if !hash(source)
            || value.client.as_ref().is_some_and(|v| !hash(v))
            || value.revision == 0
            || value.revision > super::super::MAX_VERSION
            || value.captured.records > super::super::MAX_VERSION
            || value.verified.records > super::super::MAX_VERSION
            || !hash(&value.captured.digest)
            || !hash(&value.verified.digest)
            || value.after.is_some_and(|id| id.is_nil())
            || value.complete
                && (!value.verifying || value.after.is_some() || value.captured != value.verified)
        {
            return Err(Error::SchemaUnavailable);
        }
    } else if value != empty() {
        return Err(Error::SchemaUnavailable);
    }
    Ok(value)
}
pub(in crate::cells::directory) fn initialize(context: &Transaction<'_>) -> Result<()> {
    context.put_document(KEY, &fresh())
}
pub(in crate::cells::directory) fn ensure_ready(context: &Transaction<'_>) -> Result<()> {
    if !state(context)?.complete {
        return Err(Error::SchemaUnavailable);
    }
    Ok(())
}
pub(crate) struct GetState;
impl Read for GetState {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 591;
    type Input = ();
    type Output = State;
    fn execute(context: &mut Transaction<'_>, _: ()) -> Result<State> {
        state(context)
    }
}
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub after: Option<Uuid>,
}
#[derive(Deserialize, Serialize)]
pub(crate) struct Entry {
    pub account: Uuid,
    pub preference_version: u64,
    pub enabled: bool,
    pub has_address: bool,
    pub consent: Option<Consent>,
    pub legacy: Option<LegacyConsent>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LegacyConsent {
    pub client: String,
    pub identity: crate::cells::directory::IdentityKey,
}

#[derive(Serialize)]
struct Row {
    account: Uuid,
    preference: String,
    legacy: Option<String>,
    canonical: Option<String>,
    has_jobs: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Page {
    pub query: Query,
    pub digest: String,
    pub entries: Vec<Entry>,
    pub next: Option<Uuid>,
}
fn account(key: &str, prefix: &str) -> Result<Uuid> {
    let tail = key.strip_prefix(prefix).ok_or(Error::SchemaUnavailable)?;
    let account =
        Uuid::parse_str(tail).map_err(|_| Error::Invalid("Retained email owner is invalid"))?;
    if account.is_nil() || account.to_string() != tail {
        return Err(Error::Invalid("Retained email owner is invalid"));
    }
    Ok(account)
}

fn legacy(raw: &Option<String>) -> Result<Option<LegacyConsent>> {
    let value: Option<LegacyConsent> = raw
        .as_ref()
        .map(|raw| serde_json::from_str(raw))
        .transpose()?;
    if let Some(value) = &value {
        value.identity.validate()?;
        if !hash(&value.client) {
            return Err(Error::Invalid("Retained email consent source is invalid"));
        }
    }
    Ok(value)
}

fn job_owners(
    context: &Transaction<'_>,
    after: Option<Uuid>,
) -> Result<std::collections::BTreeSet<Uuid>> {
    let mut owners = std::collections::BTreeSet::new();
    let mut cursor = after.map(|id| format!("{JOBS}{id}/~"));
    // Seek over one owner's complete job prefix; an arbitrarily large queue
    // cannot make one preparation frame unbounded or hide later owners.
    for _ in 0..=FRAME {
        let Some((key, job)) = context
            .documents_after::<Job>(JOBS, cursor.as_deref(), 1)?
            .pop()
        else {
            break;
        };
        if job.id.actor.is_nil()
            || job.id.key() != key
            || after.is_some_and(|id| job.id.actor <= id)
            || !owners.insert(job.id.actor)
        {
            return Err(Error::Invalid("Retained email job owner is inconsistent"));
        }
        cursor = Some(format!("{JOBS}{}/~", job.id.actor));
    }
    Ok(owners)
}

fn page(context: &Transaction<'_>, query: Query) -> Result<(Page, Vec<Row>)> {
    if query.after.is_some_and(|id| id.is_nil()) {
        return Err(Error::Invalid("Email preparation cursor is invalid"));
    }
    // Merge every owner source. An orphan job could otherwise become deliverable
    // after a later first opt-in reaches its captured preference version.
    let job_owners = job_owners(context, query.after)?;
    let mut owners = job_owners.clone();
    for prefix in [PREFIX, LEGACY, CANONICAL] {
        let after = query.after.map(|id| format!("{prefix}{id}"));
        for (key, _) in context.documents_after::<Value>(prefix, after.as_deref(), FRAME + 1)? {
            owners.insert(account(&key, prefix)?);
        }
    }
    let more = owners.len() > FRAME;
    let owners = owners.into_iter().take(FRAME).collect::<Vec<_>>();
    let next = more.then(|| owners.last().copied()).flatten();
    let mut entries = Vec::with_capacity(owners.len());
    let mut rows = Vec::with_capacity(owners.len());
    for account in owners {
        let raw = context
            .raw_document(&preference_key(account))?
            .ok_or(Error::Invalid("Email consent has no preference owner"))?;
        let preference: Preference = serde_json::from_str(&raw)?;
        if preference.version > super::super::MAX_VERSION
            || preference
                .address
                .as_deref()
                .is_some_and(|address| !valid_address(address))
        {
            return Err(Error::Invalid("Retained email preference is invalid"));
        }
        let row = Row {
            account,
            preference: raw,
            legacy: context.raw_document(&format!("{LEGACY}{account}"))?,
            canonical: context.raw_document(&consent_key(account))?,
            has_jobs: job_owners.contains(&account),
        };
        entries.push(Entry {
            account,
            preference_version: preference.version,
            enabled: preference.enabled,
            has_address: preference.address.is_some(),
            consent: row
                .canonical
                .as_ref()
                .map(|raw| serde_json::from_str(raw))
                .transpose()?,
            legacy: legacy(&row.legacy)?,
        });
        rows.push(row);
    }
    let digest = blake3::hash(&serde_json::to_vec(&(
        "crab retained email consent frame v2",
        &query,
        &rows,
    ))?)
    .to_hex()
    .to_string();
    Ok((
        Page {
            query,
            digest,
            entries,
            next,
        },
        rows,
    ))
}

fn original_mapping(
    context: &mut Transaction<'_>,
    account: Uuid,
    consent: &Consent,
    raw: &Option<String>,
    client: &Option<String>,
) -> Result<()> {
    let ConsentSource::Original {
        client: selected, ..
    } = &consent.source
    else {
        return Err(Error::Invalid(
            "Only reviewed original consent can be migrated",
        ));
    };
    if Some(selected) != client.as_ref() {
        return Err(Error::Invalid(
            "Email consent is not from the reviewed original client",
        ));
    }
    let current = consent::owner(context, account, consent)?;
    if current != consent.binding {
        return Err(Error::Invalid(
            "New retained consent must capture its exact existing binding",
        ));
    }
    // This is the private retained-source bridge only. Serving new consent never
    // queries origins; the immutable old origin proves which subject verified it.
    let origins = crate::cells::directory::LookupIdentities::execute(context, vec![account])?;
    if origins.as_slice() != [Some(consent.binding.identity.identity.clone())] {
        return Err(Error::Invalid(
            "Retained email identity does not match its original owner",
        ));
    }
    if let Some(legacy) = legacy(raw)?
        && (legacy.client != *selected || legacy.identity != consent.binding.identity.identity)
    {
        return Err(Error::Invalid(
            "Retained consent conflicts with its exact original companion",
        ));
    }
    Ok(())
}

pub(crate) struct Inspect;
impl Read for Inspect {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 592;
    type Input = Query;
    type Output = Page;
    fn execute(context: &mut Transaction<'_>, query: Query) -> Result<Page> {
        Ok(page(context, query)?.0)
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mapping {
    pub account: Uuid,
    pub consent: Option<Consent>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub source: String,
    pub client: Option<String>,
    pub actor: Uuid,
    pub reason: String,
    pub writers_drained: bool,
    pub expected_revision: u64,
    pub expected: String,
    pub query: Query,
    pub mappings: Vec<Mapping>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Applied(State),
    Conflict,
}
#[derive(Deserialize, Serialize)]
struct Receipt {
    digest: String,
    state: State,
}
pub(crate) struct Prepare;
impl Mutation for Prepare {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 591;
    type Input = Input;
    type Output = Outcome;
    fn execute(context: &mut Transaction<'_>, input: Input) -> Result<MutationResult<Outcome>> {
        if !hash(&input.source)
            || input.client.as_ref().is_some_and(|v| !hash(v))
            || input.actor.is_nil()
            || !input.writers_drained
            || !crate::catalog::identity::valid_reason(&input.reason)
        {
            return Err(Error::Invalid(
                "Email preparation requires a reviewed source, operator, reason and drained original writers",
            ));
        }
        let digest = blake3::hash(&serde_json::to_vec(&input)?)
            .to_hex()
            .to_string();
        let receipt_key = format!(
            "notifications/v4/email/preparation-receipts/{:016x}",
            input.expected_revision
        );
        if let Some(receipt) = context.document::<Receipt>(&receipt_key)? {
            return Ok(if receipt.digest == digest {
                MutationResult::Success(Outcome::Applied(receipt.state))
            } else {
                MutationResult::Rejected(Outcome::Conflict)
            });
        }
        let mut current = state(context)?;
        if current.fresh
            || current.complete
            || current.revision != input.expected_revision
            || current.source.as_ref().is_some_and(|v| *v != input.source)
            || current.source.is_some() && current.client != input.client
            || current.after != input.query.after
        {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        if current.source.is_none() {
            current.source = Some(input.source.clone());
            current.client = input.client.clone();
            current.captured = seed(&input.source);
            current.verified = seed(&input.source);
        }
        let (page, rows) = page(context, input.query)?;
        if page.digest != input.expected
            || input.mappings.len() > FRAME
            || input
                .mappings
                .iter()
                .map(|m| m.account)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != input.mappings.len()
            || input
                .mappings
                .iter()
                .any(|m| !page.entries.iter().any(|entry| entry.account == m.account))
        {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        for row in rows {
            let owner = row.account;
            crate::cells::directory::accounts::require(context, owner)?;
            let preference: Preference = serde_json::from_str(&row.preference)?;
            let existing: Option<Consent> = row
                .canonical
                .as_ref()
                .map(|raw| serde_json::from_str(raw))
                .transpose()?;
            let supplied = input
                .mappings
                .iter()
                .find(|mapping| mapping.account == owner);
            let consent = if current.verifying {
                let proof = context
                    .document::<Option<Consent>>(&proof_key(owner))?
                    .ok_or(Error::SchemaUnavailable)?;
                if supplied.is_some_and(|mapping| mapping.consent != proof) {
                    return Ok(MutationResult::Rejected(Outcome::Conflict));
                }
                proof
            } else if let Some(existing) = existing {
                if supplied.is_some_and(|mapping| mapping.consent.as_ref() != Some(&existing)) {
                    return Ok(MutationResult::Rejected(Outcome::Conflict));
                }
                Some(existing)
            } else {
                let selected = supplied
                    .ok_or(Error::Invalid(
                        "Every retained email preference needs an explicit consent decision",
                    ))?
                    .consent
                    .clone();
                if let Some(selected) = &selected {
                    original_mapping(context, owner, selected, &row.legacy, &current.client)?;
                }
                selected
            };
            if let Some(consent) = &consent {
                // Existing canonical bindings are immutable account evidence,
                // including independent sources and security-retired generations.
                consent::owner(context, owner, consent)?;
                exact(
                    context,
                    &consent_key(owner),
                    &serde_json::to_value(consent)?,
                    current.verifying,
                )?;
            } else if preference.enabled && preference.address.is_some() {
                return Err(Error::Invalid(
                    "Enabled retained email needs qualified consent evidence",
                ));
            }
            exact(
                context,
                &proof_key(owner),
                &serde_json::to_value(&consent)?,
                current.verifying,
            )?;
            let canonical = context.raw_document(&consent_key(owner))?;
            let summary = if current.verifying {
                &mut current.verified
            } else {
                &mut current.captured
            };
            summary.absorb(&row, canonical, &consent)?;
        }
        current.after = page.next;
        if current.after.is_none() {
            if current.verifying {
                if current.captured != current.verified {
                    return Ok(MutationResult::Rejected(Outcome::Conflict));
                }
                current.complete = true;
            } else {
                current.verifying = true;
            }
        }
        current.revision = current
            .revision
            .checked_add(1)
            .filter(|count| *count <= super::super::MAX_VERSION)
            .ok_or(Error::SchemaUnavailable)?;
        context.put_document(KEY, &current)?;
        context.put_document(
            &receipt_key,
            &Receipt {
                digest,
                state: current.clone(),
            },
        )?;
        Ok(MutationResult::Success(Outcome::Applied(current)))
    }
}
fn proof_key(account: Uuid) -> String {
    format!("notifications/v4/email/prepared-consents/{account}")
}
fn exact(context: &Transaction<'_>, key: &str, value: &Value, verify: bool) -> Result<()> {
    match context.document::<Value>(key)? {
        Some(existing) if existing == *value => Ok(()),
        None if !verify => context.put_document(key, value),
        _ => Err(Error::Invalid(
            "Email preparation consent conflicts with its reviewed source",
        )),
    }
}
#[cfg(test)]
pub(crate) mod tests;
