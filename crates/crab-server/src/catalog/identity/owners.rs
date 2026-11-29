use super::*;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Claim {
    pub repository: Uuid,
    pub identity: IdentityKey,
}

pub(super) struct Claims {
    entries: BTreeMap<Uuid, IdentityKey>,
    used: HashSet<Uuid>,
    pub(super) digest: String,
}

impl Claims {
    pub(super) fn new(input: &[Claim]) -> Result<Self, CatalogError> {
        let mut entries = BTreeMap::new();
        for claim in input {
            claim.identity.validate().map_err(|_| {
                CatalogError::Invalid("Recovered personal owner identity is invalid")
            })?;
            if claim.repository.is_nil()
                || entries
                    .insert(claim.repository, claim.identity.clone())
                    .is_some()
            {
                return Err(CatalogError::Invalid(
                    "Personal owner claims need distinct non-nil repository UUIDs",
                ));
            }
        }
        let bytes = serde_json::to_vec(&entries)?;
        let digest = blake3::Hash::from_bytes(blake3::derive_key(
            "crab catalog personal owner claims v1",
            &bytes,
        ))
        .to_hex()
        .to_string();
        Ok(Self {
            entries,
            used: HashSet::new(),
            digest,
        })
    }

    pub(super) fn resolve(
        &mut self,
        record: &Value,
        address: &str,
        issuer: &str,
        unbound: bool,
    ) -> Result<Option<IdentityKey>, CatalogError> {
        if self.entries.is_empty() {
            return Ok(None);
        }
        let id: Uuid = serde_json::from_value(required(record, "id")?.clone())?;
        let Some(identity) = self.entries.get(&id) else {
            return Ok(None);
        };
        // The original address is the retained ownership proof. A private
        // operator cannot choose a different identity, namespace or issuer.
        if !unbound
            || !is_personal_namespace(address)
            || identity.issuer != issuer
            || !legacy_namespace(identity).eq_ignore_ascii_case(address)
            || !self.used.insert(id)
        {
            return Err(CatalogError::Invalid(
                "Personal owner claim does not match one unbound original namespace",
            ));
        }
        Ok(Some(identity.clone()))
    }

    pub(super) fn complete(&self) -> Result<(), CatalogError> {
        if self.used.len() != self.entries.len() {
            return Err(CatalogError::Invalid(
                "Personal owner claim does not name a retained repository",
            ));
        }
        Ok(())
    }
}

pub(crate) fn digest(input: &[Claim]) -> Result<String, CatalogError> {
    Ok(Claims::new(input)?.digest)
}
