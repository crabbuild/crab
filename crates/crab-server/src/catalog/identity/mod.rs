use super::*;
use crate::cells::directory::IdentityKey;
use serde_json::Value;

pub(crate) mod owners;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Requirement {
    pub identity: IdentityKey,
    pub expected_account: Option<Uuid>,
    pub conflicting_accounts: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub catalog_digest: String,
    pub source: String,
    pub mappings_digest: String,
    pub owner_claims_digest: String,
    pub actor: Uuid,
    pub reason: String,
    pub version: u64,
    pub occurred_at_ms: u64,
    pub bindings: usize,
}

impl Receipt {
    pub(super) fn valid(&self, version: u64) -> bool {
        valid_digest(&self.catalog_digest)
            && valid_digest(&self.source)
            && valid_digest(&self.mappings_digest)
            && valid_digest(&self.owner_claims_digest)
            && !self.actor.is_nil()
            && valid_reason(&self.reason)
            && self.version > 0
            && self.version <= version
            && (1..=9_007_199_254_740_991).contains(&self.occurred_at_ms)
    }
}

pub(crate) fn valid_reason(reason: &str) -> bool {
    !reason.trim().is_empty()
        && reason.chars().count() <= 512
        && !reason.chars().any(char::is_control)
}

#[derive(Debug, Serialize)]
pub(crate) struct Page {
    pub catalog_digest: String,
    pub items: Vec<Requirement>,
    pub next: Option<IdentityKey>,
}

#[derive(Clone, Copy)]
enum Kind {
    Member,
    Actor,
    Recipient,
    Deletion,
    PersonalOwner,
}

struct Slot {
    path: String,
    identity: IdentityKey,
    expected: Option<Uuid>,
    kind: Kind,
}

pub(crate) struct Legacy {
    document: Value,
    etag: ETag,
    pub digest: String,
    source: String,
    issuer: String,
    local: bool,
    slots: Vec<Slot>,
    owners: owners::Claims,
}

pub(crate) enum Snapshot {
    Legacy(Box<Legacy>),
    Prepared(Box<CatalogDocument>),
}

fn array<'a>(value: &'a Value, field: &str) -> Result<&'a [Value], CatalogError> {
    match value.get(field) {
        None => Ok(&[]),
        Some(value) => value
            .as_array()
            .map(Vec::as_slice)
            .ok_or(CatalogError::Invalid(
                "catalog identity source collection is invalid",
            )),
    }
}

fn actor(value: &Value) -> Result<IdentityKey, CatalogError> {
    let actor: MembershipActor = serde_json::from_value(value.clone())?;
    if !valid_actor(&actor) {
        return Err(CatalogError::Invalid(
            "catalog identity source actor is invalid",
        ));
    }
    Ok(IdentityKey {
        issuer: actor.issuer,
        subject: actor.subject,
    })
}

fn required<'a>(value: &'a Value, field: &str) -> Result<&'a Value, CatalogError> {
    value.get(field).ok_or(CatalogError::Invalid(
        "catalog identity source field is missing",
    ))
}

fn legacy_namespace(identity: &IdentityKey) -> String {
    // This recipe belongs only to explicit preparation of retained schema 3.
    // Serving ownership never derives authority from an owner address.
    let bytes = format!("{}\0{}", identity.issuer, identity.subject);
    let digest = blake3::Hash::from_bytes(blake3::derive_key(
        "crab personal repository namespace v1",
        bytes.as_bytes(),
    ));
    format!("user-{}", &digest.to_hex()[..32])
}

impl Legacy {
    fn new(
        document: Value,
        body: &[u8],
        etag: ETag,
        source: &str,
        issuer: Option<&str>,
        owners: owners::Claims,
    ) -> Result<Self, CatalogError> {
        if document
            .get("pending_membership_audit")
            .is_some_and(|value| !value.is_null())
            || document
                .get("pending_membership_changes")
                .is_some_and(|value| value.as_object().is_none_or(|value| !value.is_empty()))
        {
            return Err(CatalogError::Invalid(
                "Finish pending catalog membership changes and audit with the original binary before identity preparation",
            ));
        }
        if document.get("identity_preparation").is_some() {
            return Err(CatalogError::Invalid(
                "catalog identity source already contains a preparation receipt",
            ));
        }
        let mut hash = blake3::Hasher::new_derive_key("crab catalog identity preparation v3");
        hash.update(source.as_bytes());
        hash.update(owners.digest.as_bytes());
        hash.update(body);
        let mut result = Self {
            document,
            etag,
            source: source.into(),
            issuer: issuer.unwrap_or("urn:crab:local").into(),
            local: issuer.is_none(),
            digest: hash.finalize().to_hex().to_string(),
            slots: Vec::new(),
            owners,
        };
        result.inventory()?;
        Ok(result)
    }

    fn member(
        &mut self,
        value: &Value,
        path: String,
        expected: Option<Uuid>,
    ) -> Result<(), CatalogError> {
        if value.get("account").is_some() {
            return Err(CatalogError::Invalid(
                "schema-3 member unexpectedly contains an account UUID",
            ));
        }
        let subject = required(value, "subject")?
            .as_str()
            .ok_or(CatalogError::Invalid("catalog member subject is invalid"))?;
        // Preserve the tagged grant contract before removing its subject.
        // Conversion must never turn an invalid old grant into valid authority.
        if subject.trim() != subject
            || subject.is_empty()
            || subject.chars().count() > 512
            || subject.chars().any(char::is_control)
        {
            return Err(CatalogError::Invalid("catalog member subject is invalid"));
        }
        let identity = IdentityKey {
            issuer: self.issuer.clone(),
            subject: subject.into(),
        };
        identity
            .validate()
            .map_err(|_| CatalogError::Invalid("catalog member identity is invalid"))?;
        self.slots.push(Slot {
            path,
            identity,
            expected,
            kind: Kind::Member,
        });
        Ok(())
    }

    fn record(&mut self, value: &Value, path: &str) -> Result<(), CatalogError> {
        // Retained and serving catalogs use the same state spelling. Reject a
        // malformed source before presenting account conversion choices.
        serde_json::from_value::<RepositoryApplicationState>(
            required(value, "application")?.clone(),
        )?;
        let members = array(value, "members")?;
        for (index, member) in members.iter().enumerate() {
            self.member(member, format!("{path}/members/{index}"), None)?;
        }
        for field in ["personal_owner", "fork_owner", "fork_creator"] {
            if let Some(value) = value.get(field).filter(|value| !value.is_null()) {
                self.slots.push(Slot {
                    path: format!("{path}/{field}"),
                    identity: actor(value)?,
                    expected: None,
                    kind: Kind::Actor,
                });
            }
        }
        if let Some(offer) = value.get("transfer").filter(|value| !value.is_null()) {
            self.slots.push(Slot {
                path: format!("{path}/transfer/requester"),
                identity: actor(required(offer, "requester")?)?,
                expected: None,
                kind: Kind::Actor,
            });
            let recipient = required(offer, "recipient")?;
            if recipient.get("kind").and_then(Value::as_str) == Some("account") {
                if recipient.get("authority").is_some() {
                    return Err(CatalogError::Invalid(
                        "schema-3 recipient unexpectedly contains account authority",
                    ));
                }
                self.slots.push(Slot {
                    path: format!("{path}/transfer/recipient"),
                    identity: actor(required(recipient, "identity")?)?,
                    expected: None,
                    kind: Kind::Recipient,
                });
            }
        }
        let owner = required(value, "owner")?
            .as_str()
            .ok_or(CatalogError::Invalid("catalog owner is invalid"))?;
        let unbound = value.get("organization").is_none_or(Value::is_null)
            && value.get("personal_owner").is_none_or(Value::is_null)
            && value.get("fork_owner").is_none_or(Value::is_null);
        let recovered = self.owners.resolve(value, owner, &self.issuer, unbound)?;
        if unbound && (is_personal_namespace(owner) || (self.local && owner == LOCAL_NAMESPACE)) {
            let local = AccountActor::local().identity;
            let identity = if let Some(identity) = recovered {
                identity
            } else if self.local && owner == LOCAL_NAMESPACE {
                IdentityKey {
                    issuer: local.issuer,
                    subject: local.subject,
                }
            } else {
                let candidates = members
                    .iter()
                    .filter_map(|member| member.get("subject").and_then(Value::as_str))
                    .map(|subject| IdentityKey {
                        issuer: self.issuer.clone(),
                        subject: subject.into(),
                    })
                    .filter(|identity| legacy_namespace(identity).eq_ignore_ascii_case(owner))
                    .collect::<Vec<_>>();
                match candidates.as_slice() {
                    [identity] => identity.clone(),
                    _ => {
                        return Err(CatalogError::Invalid(
                            "Unbound personal namespace needs its original owner resolved before catalog preparation",
                        ));
                    }
                }
            };
            self.slots.push(Slot {
                path: path.into(),
                identity,
                expected: None,
                kind: Kind::PersonalOwner,
            });
        }
        Ok(())
    }

    fn inventory(&mut self) -> Result<(), CatalogError> {
        // Work on one bounded raw snapshot. No schema-3 DTO is available to
        // ordinary serving, and all unknown fields face schema-4 validation.
        let document = self.document.clone();
        for (index, record) in array(&document, "repositories")?.iter().enumerate() {
            self.record(record, &format!("/repositories/{index}"))?;
        }
        for (index, deleted) in array(&document, "deleted_repositories")?.iter().enumerate() {
            if deleted.get("requester").is_some() {
                return Err(CatalogError::Invalid(
                    "schema-3 deletion unexpectedly contains account authority",
                ));
            }
            self.record(
                required(deleted, "repository")?,
                &format!("/deleted_repositories/{index}/repository"),
            )?;
            match deleted.get("retired_for_removal").and_then(Value::as_bool) {
                Some(true) => {}
                None | Some(false) => self.slots.push(Slot {
                    path: format!("/deleted_repositories/{index}"),
                    identity: actor(required(deleted, "actor")?)?,
                    expected: None,
                    kind: Kind::Deletion,
                }),
            }
        }
        if let Some(organizations) = document.get("former_repository_grants") {
            for (organization, accounts) in organizations.as_object().ok_or(
                CatalogError::Invalid("former repository grants are invalid"),
            )? {
                for (account, retained) in accounts
                    .as_object()
                    .ok_or(CatalogError::Invalid("former grant accounts are invalid"))?
                {
                    let expected = Uuid::parse_str(account).map_err(|_| {
                        CatalogError::Invalid("former grant account UUID is invalid")
                    })?;
                    if expected.is_nil() {
                        return Err(CatalogError::Invalid("former grant account UUID is nil"));
                    }
                    for (repository, grant) in required(retained, "grants")?
                        .as_object()
                        .ok_or(CatalogError::Invalid("archived grants are invalid"))?
                    {
                        self.member(required(grant, "member")?, format!("/former_repository_grants/{organization}/{account}/grants/{repository}/member"), Some(expected))?;
                    }
                }
            }
        }
        self.owners.complete()
    }

    fn local_authority(&self, slot: &Slot) -> bool {
        let local = AccountActor::local().identity;
        self.local
            && !matches!(slot.kind, Kind::Member)
            && slot.identity.issuer == local.issuer
            && slot.identity.subject == local.subject
    }

    pub(crate) fn requirements(&self) -> Vec<Requirement> {
        let mut entries: BTreeMap<_, Requirement> = BTreeMap::new();
        for slot in &self.slots {
            if self.local_authority(slot) {
                continue;
            }
            let entry = entries
                .entry((slot.identity.issuer.clone(), slot.identity.subject.clone()))
                .or_insert_with(|| Requirement {
                    identity: slot.identity.clone(),
                    expected_account: None,
                    conflicting_accounts: false,
                });
            if let Some(expected) = slot.expected {
                if entry
                    .expected_account
                    .is_some_and(|previous| previous != expected)
                {
                    entry.conflicting_accounts = true;
                } else {
                    entry.expected_account = Some(expected);
                }
            }
        }
        entries.into_values().collect()
    }

    pub(crate) fn page(
        &self,
        expected: Option<&str>,
        after: Option<&IdentityKey>,
    ) -> Result<Page, CatalogError> {
        if after.is_some() && expected.is_none() {
            return Err(CatalogError::Invalid(
                "Catalog identity pagination requires its snapshot digest",
            ));
        }
        if expected.is_some_and(|expected| expected != self.digest) {
            return Err(CatalogError::Conflict);
        }
        let mut items: Vec<_> = self
            .requirements()
            .into_iter()
            .filter(|entry| {
                after.is_none_or(|after| {
                    (&entry.identity.issuer, &entry.identity.subject)
                        > (&after.issuer, &after.subject)
                })
            })
            .take(51)
            .collect();
        let more = items.len() > 50;
        items.truncate(50);
        let next = more
            .then(|| items.last().map(|entry| entry.identity.clone()))
            .flatten();
        Ok(Page {
            catalog_digest: self.digest.clone(),
            items,
            next,
        })
    }

    pub(crate) fn convert(
        &self,
        root: &StorageRoot,
        accounts: &BTreeMap<(String, String), Uuid>,
        actor: Uuid,
        reason: String,
    ) -> Result<CatalogDocument, CatalogError> {
        if actor.is_nil() || !valid_reason(&reason) {
            return Err(CatalogError::Invalid(
                "Catalog preparation needs a registered operator and reason",
            ));
        }
        let requirements = self.requirements();
        if requirements.len() != accounts.len()
            || requirements.iter().any(|entry| {
                entry.conflicting_accounts
                    || entry.identity.issuer != self.issuer
                    || accounts
                        .get(&(
                            entry.identity.issuer.clone(),
                            entry.identity.subject.clone(),
                        ))
                        .is_none_or(|id| {
                            id.is_nil()
                                || entry
                                    .expected_account
                                    .is_some_and(|expected| expected != *id)
                        })
            })
        {
            return Err(CatalogError::Invalid(
                "Resolve all catalog identities against their existing Directory accounts before preparation",
            ));
        }
        let mut document = self.document.clone();
        for slot in &self.slots {
            let authority = if self.local_authority(slot) {
                AccountAuthority::Local
            } else {
                AccountAuthority::Account {
                    account: *accounts
                        .get(&(slot.identity.issuer.clone(), slot.identity.subject.clone()))
                        .ok_or(CatalogError::Conflict)?,
                }
            };
            let value = document
                .pointer_mut(&slot.path)
                .ok_or(CatalogError::Invalid(
                    "catalog preparation target is missing",
                ))?;
            let qualified = || AccountActor {
                authority,
                identity: MembershipActor {
                    issuer: slot.identity.issuer.clone(),
                    subject: slot.identity.subject.clone(),
                },
            };
            match slot.kind {
                Kind::Member => {
                    let object = value
                        .as_object_mut()
                        .ok_or(CatalogError::Invalid("catalog member is invalid"))?;
                    object.remove("subject");
                    object.insert(
                        "account".into(),
                        serde_json::to_value(authority.account().ok_or(CatalogError::Invalid(
                            "Repository member needs an account UUID",
                        ))?)?,
                    );
                }
                Kind::Actor => *value = serde_json::to_value(qualified())?,
                Kind::Recipient => {
                    let object = value
                        .as_object_mut()
                        .ok_or(CatalogError::Invalid("transfer recipient is invalid"))?;
                    object.remove("identity");
                    object.insert("authority".into(), serde_json::to_value(authority)?);
                }
                Kind::Deletion | Kind::PersonalOwner => {
                    let object = value
                        .as_object_mut()
                        .ok_or(CatalogError::Invalid("catalog owner is invalid"))?;
                    let (field, replacement) = match slot.kind {
                        Kind::Deletion => ("requester", serde_json::to_value(authority)?),
                        _ => ("personal_owner", serde_json::to_value(qualified())?),
                    };
                    object.insert(field.into(), replacement);
                }
            }
        }
        document["schema_version"] = SCHEMA_VERSION.into();
        let version = required(&document, "version")?
            .as_u64()
            .and_then(|version| version.checked_add(1))
            .ok_or(CatalogError::Conflict)?;
        document["version"] = version.into();
        let mapping_bytes = serde_json::to_vec(&accounts.iter().collect::<Vec<_>>())?;
        let receipt = Receipt {
            catalog_digest: self.digest.clone(),
            source: self.source.clone(),
            mappings_digest: blake3::Hash::from_bytes(blake3::derive_key(
                "crab catalog account mappings v1",
                &mapping_bytes,
            ))
            .to_hex()
            .to_string(),
            actor,
            reason,
            version,
            occurred_at_ms: catalog_time_ms()?,
            bindings: self.slots.len(),
            owner_claims_digest: self.owners.digest.clone(),
        };
        document["identity_preparation"] = serde_json::to_value(receipt)?;
        let document: CatalogDocument = serde_json::from_value(document)?;
        document.validate(root)?;
        Ok(document)
    }
}

impl CatalogStore {
    pub(crate) async fn identity_source(
        &self,
        source: &str,
        issuer: Option<&str>,
        owner_claims: &[owners::Claim],
    ) -> Result<Snapshot, CatalogError> {
        if !valid_digest(source) {
            return Err(CatalogError::Invalid(
                "catalog preparation source fingerprint is invalid",
            ));
        }
        let owners = owners::Claims::new(owner_claims)?;
        let (body, etag) = self
            .root
            .store
            .get_with_etag_bounded(&self.path, MAX_CATALOG_BYTES)
            .await?;
        let document: Value = serde_json::from_slice(&body)?;
        match required(&document, "schema_version")?.as_u64() {
            Some(3) => Ok(Snapshot::Legacy(Box::new(Legacy::new(
                document, &body, etag, source, issuer, owners,
            )?))),
            Some(version) if version == u64::from(SCHEMA_VERSION) => {
                let document: CatalogDocument = serde_json::from_value(document)?;
                document.validate(&self.root)?;
                Ok(Snapshot::Prepared(Box::new(document)))
            }
            _ => Err(CatalogError::Invalid(
                "unsupported catalog schema for account preparation",
            )),
        }
    }

    pub(crate) async fn commit_identity_preparation(
        &self,
        source: Legacy,
        document: &CatalogDocument,
    ) -> Result<(), CatalogError> {
        document.validate(&self.root)?;
        if document
            .identity_preparation
            .as_ref()
            .is_none_or(|receipt| {
                receipt.catalog_digest != source.digest || receipt.source != source.source
            })
        {
            return Err(CatalogError::Conflict);
        }
        if !self.write_document(document, Some(source.etag)).await? {
            return Err(CatalogError::Conflict);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
