use super::*;
use serde::de::DeserializeOwned;

const COMPACT_LEDGER_SLOTS: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Holder {
    pub holder: String,
    pub expires_at_backend: i64,
    pub lease_secs: u64,
}

impl Holder {
    pub fn new(holder: &str, now: i64, ttl: Duration) -> Result<Self> {
        let expires_at_backend = now
            .checked_add(i64::try_from(ttl.as_secs()).map_err(|_| {
                malformed(
                    "gc-fence",
                    "lease duration exceeds the backend expiry range",
                )
            })?)
            .ok_or_else(|| malformed("gc-fence", "backend expiry exhausted"))?;
        Ok(Self {
            holder: holder.to_owned(),
            expires_at_backend,
            lease_secs: ttl.as_secs(),
        })
    }

    fn validate(&self, path: &str) -> Result<()> {
        if self.holder.is_empty() || self.expires_at_backend <= 0 || self.lease_secs == 0 {
            return Err(malformed(path, "invalid holder lease fields"));
        }
        Ok(())
    }

    pub fn blocks(&self, now: i64) -> bool {
        self.expires_at_backend
            .saturating_add(DEFAULT_GC_FENCE_QUARANTINE.as_secs() as i64)
            > now
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Control {
    pub schema_version: u32,
    pub incarnation: String,
    pub epoch: u64,
    pub writer_epoch: u64,
    // A direct writer invalidates all older sealed plans once per sweep.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub direct_epoch: u64,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub direct_refs: std::collections::BTreeSet<String>,
    pub ready: bool,
    #[serde(deserialize_with = "required_option")]
    pub sweep: Option<Holder>,
    #[serde(deserialize_with = "required_option")]
    pub acquisition: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "publication"
    )]
    pub publication: Option<PublicationRoot>,
}

// An absent field is an unenrolled repository. Explicit null must never
// silently restore unrestricted admission.
fn publication<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<PublicationRoot>, D::Error> {
    PublicationRoot::deserialize(de).map(Some)
}

impl Control {
    pub fn empty() -> Self {
        Self {
            schema_version: GC_FENCE_SCHEMA_VERSION,
            incarnation: uuid::Uuid::now_v7().to_string(),
            epoch: 0,
            writer_epoch: 0,
            direct_epoch: 0,
            direct_refs: Default::default(),
            ready: false,
            sweep: None,
            acquisition: None,
            publication: None,
        }
    }

    pub fn validate(&self, path: &str) -> Result<()> {
        validate_identity(path, self.schema_version, &self.incarnation)?;
        if let Some(root) = &self.publication {
            root.validate(path)?;
        }
        if self.direct_refs.len() > GC_FENCE_MAX_WRITERS
            || self
                .direct_refs
                .iter()
                .any(|name| !publication_pin::eligible(name))
        {
            return Err(malformed(path, "invalid direct branch registrations"));
        }
        if self.direct_epoch > self.epoch {
            return Err(malformed(path, "direct writer epoch exceeds sweep history"));
        }
        if !self.ready && self.sweep.is_some() {
            return Err(malformed(path, "uninitialized fence has a sweep holder"));
        }
        if self.sweep.is_some() != self.acquisition.is_some()
            || self.acquisition.as_ref().is_some_and(|id| {
                !uuid::Uuid::try_parse(id)
                    .is_ok_and(|uuid| uuid.get_version_num() == 7 && uuid.to_string() == *id)
            })
        {
            return Err(malformed(path, "invalid sweep acquisition identity"));
        }
        if let Some(holder) = &self.sweep {
            holder.validate(path)?;
        }
        Ok(())
    }

    pub fn slot_limit(&self) -> u64 {
        // Reserve an even budget per slot, including the release increment.
        // Summation can therefore never overflow the persisted journal token.
        ((u64::MAX - self.writer_epoch) / GC_FENCE_MAX_WRITERS as u64) & !1
    }

    pub fn ledger_width(&self) -> usize {
        if self.schema_version == INDIVIDUAL_SLOT_SCHEMA {
            1
        } else {
            COMPACT_LEDGER_SLOTS
        }
    }

    pub fn ledger_path(&self, path: &str, slot: usize) -> String {
        if self.ledger_width() == 1 {
            slot_path(path, &self.incarnation, slot)
        } else {
            let ledger = slot / self.ledger_width();
            format!("{path}/writers/{}/ledger-{ledger:02}", self.incarnation)
        }
    }

    pub fn ledgers(&self, path: &str) -> impl Iterator<Item = String> {
        (0..GC_FENCE_MAX_WRITERS)
            .step_by(self.ledger_width())
            .map(move |slot| self.ledger_path(path, slot))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Slot {
    pub schema_version: u32,
    pub incarnation: String,
    pub epoch: u64,
    #[serde(deserialize_with = "required_option")]
    pub writer: Option<Holder>,
}

// Nullable authority fields must still be present: an omitted holder is
// malformed storage, never permission to treat a live claim as released.
pub(super) fn required_option<'de, D, T>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

impl Slot {
    pub fn empty(control: &Control) -> Self {
        Self {
            schema_version: control.schema_version,
            incarnation: control.incarnation.clone(),
            epoch: 0,
            writer: None,
        }
    }

    pub fn validate(&self, path: &str, control: &Control) -> Result<()> {
        validate_identity(path, self.schema_version, &self.incarnation)?;
        if self.schema_version != control.schema_version
            || self.incarnation != control.incarnation
            || self.epoch > control.slot_limit()
            || self.writer.is_some() != (self.epoch % 2 == 1)
        {
            return Err(malformed(path, "invalid writer slot identity or history"));
        }
        if let Some(holder) = &self.writer {
            holder.validate(path)?;
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriterLedger {
    pub slots: Vec<Slot>,
}

impl WriterLedger {
    pub fn empty(control: &Control) -> Self {
        Self {
            slots: vec![Slot::empty(control); control.ledger_width()],
        }
    }

    pub fn decode(path: &str, body: &[u8], control: &Control) -> Result<Self> {
        let ledger: Self = if control.ledger_width() == 1 {
            Self {
                slots: vec![decode(path, body)?],
            }
        } else {
            decode(path, body)?
        };
        if ledger.slots.len() != control.ledger_width() {
            return Err(malformed(path, "incorrect writer ledger width"));
        }
        for slot in &ledger.slots {
            slot.validate(path, control)?;
        }
        Ok(ledger)
    }

    pub fn encode(&self, path: &str) -> Result<Bytes> {
        // `empty` and `decode` tie the width to the schema, so a lone slot is
        // the individual-object layout.
        match self.slots.as_slice() {
            [slot] => encode(path, slot),
            _ => encode(path, self),
        }
    }
}

fn validate_identity(path: &str, version: u32, incarnation: &str) -> Result<()> {
    if !matches!(version, INDIVIDUAL_SLOT_SCHEMA | GC_FENCE_SCHEMA_VERSION) {
        return Err(malformed(
            path,
            "unsupported GC fence schema; quiesce and run crab migrate gc-fence",
        ));
    }
    if !uuid::Uuid::try_parse(incarnation)
        .is_ok_and(|id| id.get_version_num() == 7 && id.to_string() == incarnation)
    {
        return Err(malformed(path, "invalid domain incarnation"));
    }
    Ok(())
}

pub(super) fn slot_path(path: &str, incarnation: &str, slot: usize) -> String {
    format!("{path}/writers/{incarnation}/{slot:02}")
}

pub(super) fn encode<T: Serialize>(path: &str, value: &T) -> Result<Bytes> {
    serde_json::to_vec(value)
        .map(Bytes::from)
        .map_err(|source| CoordinationError::Serialize {
            key: path.to_owned(),
            context: "GC fence state",
            source,
        })
}

pub(super) fn decode<T: DeserializeOwned>(path: &str, body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|source| malformed(path, &source.to_string()))
}

pub(super) async fn load_control(
    store: &Arc<dyn ObjectStore>,
    path: &str,
) -> Result<(Control, UpdateVersion)> {
    let (body, version) = get_with_version(store, &Path::from(path))
        .await
        .map_err(|source| store_error(path, source))?;
    let control: Control = decode(path, &body)?;
    control.validate(path)?;
    Ok((control, version))
}

pub(super) async fn load_ledger(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    control: &Control,
) -> Result<(WriterLedger, UpdateVersion)> {
    // Missing initialized ledgers are corruption, never empty history. GC
    // reads every known slot rather than relying on provider LIST snapshots.
    let (body, version) = get_with_version(store, &Path::from(path))
        .await
        .map_err(|source| store_error(path, source))?;
    Ok((WriterLedger::decode(path, &body, control)?, version))
}

pub(super) async fn initialize_ledgers(
    store: &Arc<dyn ObjectStore>,
    path: &str,
    control: &Control,
) -> Result<()> {
    let empty = WriterLedger::empty(control);
    for key in control.ledgers(path) {
        match create_strict(store, &Path::from(key.as_str()), empty.encode(&key)?).await {
            Ok(_) => {}
            Err(
                object_store::Error::AlreadyExists { .. }
                | object_store::Error::Precondition { .. },
            ) => {
                let (ledger, _) = load_ledger(store, &key, control).await?;
                if ledger.slots.iter().any(|slot| slot.epoch != 0) {
                    return Err(malformed(
                        &key,
                        "uninitialized fence contains writer history",
                    ));
                }
            }
            Err(source) => return Err(store_error(&key, source)),
        }
    }
    Ok(())
}

pub(super) async fn ready_control(
    store: &Arc<dyn ObjectStore>,
    path: &str,
) -> Result<(Control, UpdateVersion)> {
    for _ in 0..GC_FENCE_MAX_CAS_ATTEMPTS {
        let (mut control, version) = match get_with_version(store, &Path::from(path)).await {
            Ok((body, version)) => {
                let control: Control = decode(path, &body)?;
                control.validate(path)?;
                (control, version)
            }
            Err(object_store::Error::NotFound { .. }) => {
                let control = Control::empty();
                match create_strict(store, &Path::from(path), encode(path, &control)?).await {
                    Ok(version) if version.e_tag.is_some() || version.version.is_some() => {
                        (control, version)
                    }
                    Ok(_)
                    | Err(
                        object_store::Error::AlreadyExists { .. }
                        | object_store::Error::Precondition { .. },
                    ) => continue,
                    Err(source) => return Err(store_error(path, source)),
                }
            }
            Err(source) => return Err(store_error(path, source)),
        };
        if control.ready {
            return Ok((control, version));
        }
        if let Err(error) = initialize_ledgers(store, path, &control).await {
            // Another initializer can publish readiness and admit writers
            // while this initializer is still inspecting its zero ledgers.
            let (fresh, version) = load_control(store, path).await?;
            if fresh.ready && fresh.incarnation == control.incarnation {
                return Ok((fresh, version));
            }
            return Err(error);
        }
        control.ready = true;
        match update(store, &Path::from(path), encode(path, &control)?, version).await {
            Ok(version) => return Ok((control, version)),
            Err(
                object_store::Error::AlreadyExists { .. }
                | object_store::Error::Precondition { .. },
            ) => continue,
            Err(source) => return Err(store_error(path, source)),
        }
    }
    Err(conflict(path))
}
