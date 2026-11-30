use super::*;

fn classify(key: &str) -> Result<Kind> {
    KINDS
        .into_iter()
        .find(|kind| *kind != Kind::Namespace && key.starts_with(kind.prefix()))
        .ok_or(Error::Invalid(
            "Retained watch namespace contains an unsupported key",
        ))
}

pub(super) fn old_hash(identity: &IdentityKey) -> Result<String> {
    identity.validate()?;
    let mut hash = blake3::Hasher::new_derive_key("crab repository notification account v1");
    hash.update(identity.issuer.as_bytes());
    hash.update(b"\0");
    hash.update(identity.subject.as_bytes());
    Ok(hash.finalize().to_hex().to_string())
}
fn suffix<'a>(kind: Kind, key: &'a str) -> Result<&'a str> {
    key.strip_prefix(kind.prefix())
        .ok_or(Error::Invalid("Watch source key is invalid"))
}
fn subject(value: &str) -> Result<Subject> {
    let (kind, number) = value
        .split_once('/')
        .ok_or(Error::Invalid("Watch discussion key is invalid"))?;
    let kind = match kind {
        "issue" => SubjectKind::Issue,
        "pull" => SubjectKind::Pull,
        _ => return Err(Error::Invalid("Watch discussion key is invalid")),
    };
    let number = u64::from_str_radix(number, 16)
        .map_err(|_| Error::Invalid("Watch discussion key is invalid"))?;
    crate::cells::repository::validate_number(number)?;
    let subject = Subject { kind, number };
    if subject.key() != value {
        return Err(Error::Invalid("Watch discussion key is invalid"));
    }
    Ok(subject)
}
fn owner_hash(kind: Kind, key: &str) -> Result<Option<&str>> {
    if kind == Kind::Namespace {
        return owner_hash(classify(key)?, key);
    }
    let tail = suffix(kind, key)?;
    let hash = match kind {
        Kind::Preferences | Kind::Active => Some(tail),
        Kind::Discussions => {
            if let Some((discussion, pending)) = tail.split_once("/pending-follows/") {
                subject(discussion)?;
                let (activity, event) = pending
                    .split_once('/')
                    .ok_or(Error::Invalid("Pending follow key is invalid"))?;
                if activity.len() != 16
                    || event.len() != 32
                    || !activity
                        .bytes()
                        .chain(event.bytes())
                        .all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err(Error::Invalid("Pending follow key is invalid"));
                }
                None
            } else {
                let (discussion, owner) = tail
                    .split_once("/preferences/")
                    .or_else(|| tail.split_once("/active/"))
                    .ok_or(Error::Invalid("Watch discussion source key is invalid"))?;
                subject(discussion)?;
                Some(owner)
            }
        }
        Kind::Chronology => Some(
            tail.split_once('/')
                .ok_or(Error::Invalid("Watch chronology key is invalid"))?
                .0,
        ),
        Kind::Releases => tail.strip_prefix("active/"),
        _ => None,
    };
    if hash.is_some_and(|hash| !hash_valid(hash)) {
        return Err(Error::Invalid("Watch owner digest is invalid"));
    }
    Ok(hash)
}
pub(super) fn inspect(kind: Kind, key: &str, value: &Value) -> Result<Entry> {
    if kind == Kind::Namespace {
        return inspect(classify(key)?, key, value);
    }
    let mut entry = Entry {
        key: key.into(),
        digest: blake3::hash(&serde_json::to_vec(value)?)
            .to_hex()
            .to_string(),
        identities: Vec::new(),
        opaque: owner_hash(kind, key)?
            .into_iter()
            .map(str::to_owned)
            .collect(),
        attribution: None,
    };
    if matches!(kind, Kind::Active)
        || matches!(kind, Kind::Discussions) && key.contains("/active/")
        || kind == Kind::Releases && suffix(kind, key)?.starts_with("active/")
    {
        let identity: IdentityKey = serde_json::from_value(value.clone())?;
        if entry.opaque.as_slice() != [old_hash(&identity)?] {
            return Err(Error::Invalid(
                "Retained watch index identity disagrees with its key",
            ));
        }
        entry.identities.push(identity);
    }
    if matches!(kind, Kind::FollowOutbox | Kind::MentionOutbox) {
        let event: OriginalEvent = serde_json::from_value(value.clone())?;
        event.validate(kind, key)?;
        entry.identities = event.reviewers;
        entry.attribution = Some(event.actor);
    }
    if kind == Kind::Releases && suffix(kind, key)?.starts_with("outbox/") {
        let event: OriginalRelease = serde_json::from_value(value.clone())?;
        event.validate(key)?;
        entry.attribution = Some(event.publisher);
    }
    Ok(entry)
}
pub(super) fn mapping_key(hash: &str) -> String {
    format!("{CURRENT}preparation-accounts/{hash}")
}
pub(super) fn actor_key(key: &str) -> String {
    format!(
        "{CURRENT}preparation-actors/{}",
        blake3::hash(key.as_bytes()).to_hex()
    )
}
fn mapped(context: &Transaction<'_>, hash: &str) -> Result<Uuid> {
    let mapping = context
        .document::<AccountMapping>(&mapping_key(hash))?
        .ok_or(Error::Invalid(
            "Retained watch owner needs an explicit account mapping",
        ))?;
    if old_hash(&mapping.identity)? != hash {
        return Err(Error::SchemaUnavailable);
    }
    account_key(mapping.account)
}
fn actor(
    context: &Transaction<'_>,
    key: &str,
    attribution: &RepositoryAuthor,
) -> Result<ActorAuthority> {
    let actor = context
        .document::<RepositoryActor>(&actor_key(key))?
        .ok_or(Error::Invalid(
            "Retained watch sender needs explicit authority",
        ))?;
    if actor.attribution != *attribution {
        return Err(Error::Invalid("Watch sender attribution changed"));
    }
    actor.authority.validate().map_err(Error::Invalid)?;
    Ok(actor.authority)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalEvent {
    id: Uuid,
    target: crate::cells::repository::collaboration::Target,
    version: u64,
    actor: RepositoryAuthor,
    created_at_ms: u64,
    previous: Vec<mentions::Mention>,
    current: Vec<mentions::Mention>,
    #[serde(default)]
    reviewers: Vec<IdentityKey>,
    #[serde(default)]
    assignees: Vec<Uuid>,
    #[serde(default)]
    watch: Option<OriginalWatch>,
    #[serde(default)]
    follow: Option<mentions::FollowSource>,
    #[serde(default)]
    transfer_origin: Option<Uuid>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalWatch {
    before: Option<[u8; 32]>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalRelease {
    sequence: u64,
    number: u64,
    id: Uuid,
    publisher: RepositoryAuthor,
    published_at_ms: u64,
    before: Option<[u8; 32]>,
}

impl OriginalEvent {
    fn validate(&self, kind: Kind, key: &str) -> Result<()> {
        if self.id.is_nil() || self.created_at_ms > crate::cells::repository::MAX_NUMBER {
            return Err(Error::Invalid("Retained notice identity is invalid"));
        }
        self.target.validate()?;
        let expected = if kind == Kind::FollowOutbox {
            let follow = self
                .follow
                .ok_or(Error::Invalid("Retained follow source is missing"))?;
            crate::cells::repository::validate_number(follow.activity)?;
            if follow.event != self.id || follow.activity != self.version {
                return Err(Error::Invalid("Retained follow identity is inconsistent"));
            }
            format!(
                "{}{:016x}/{:032x}",
                kind.prefix(),
                !follow.activity,
                !follow.event.as_u128()
            )
        } else {
            if self.follow.is_some() {
                return Err(Error::Invalid("Retained mention queue has a follow source"));
            }
            format!(
                "{}{:016x}/{:032x}",
                kind.prefix(),
                !self.created_at_ms,
                !self.id.as_u128()
            )
        };
        if expected != key {
            return Err(Error::Invalid(
                "Retained notice key disagrees with its identity",
            ));
        }
        Ok(())
    }
}
impl OriginalRelease {
    fn validate(&self, key: &str) -> Result<()> {
        crate::cells::repository::validate_number(self.sequence)?;
        crate::cells::repository::validate_number(self.number)?;
        if self.id.is_nil()
            || self.published_at_ms > crate::cells::repository::MAX_NUMBER
            || key != format!("{}outbox/{:016x}", Kind::Releases.prefix(), !self.sequence)
        {
            return Err(Error::Invalid(
                "Retained release notice identity is inconsistent",
            ));
        }
        Ok(())
    }
}

pub(super) fn convert(
    context: &Transaction<'_>,
    kind: Kind,
    key: &str,
    value: &Value,
) -> Result<(String, Value)> {
    if kind == Kind::Namespace {
        return convert(context, classify(key)?, key, value);
    }
    let tail = suffix(kind, key)?;
    let mut target = if kind == Kind::MentionOutbox {
        format!("{CURRENT}mentions/outbox/{tail}")
    } else {
        key.replacen(ORIGINAL, CURRENT, 1)
    };
    let mut converted = value.clone();
    if let Some(hash) = owner_hash(kind, key)? {
        let account = mapped(context, hash)?;
        target = target.replace(hash, &key_text(account));
        if kind == Kind::Active
            || kind == Kind::Discussions && key.contains("/active/")
            || kind == Kind::Releases && tail.starts_with("active/")
        {
            converted = serde_json::to_value(account)?;
        }
    }
    match kind {
        Kind::Active => {
            let preference = context
                .document::<Subscription>(&format!("{}{tail}", Kind::Preferences.prefix()))?
                .ok_or(Error::Invalid("Retained watcher index has no preference"))?;
            if preference.issues_after.is_none() && preference.pulls_after.is_none() {
                return Err(Error::Invalid("Retained watcher index is not active"));
            }
        }
        Kind::Discussions if key.contains("/active/") => {
            let preference_key = key.replacen("/active/", "/preferences/", 1);
            let preference = context
                .document::<ThreadSubscription>(&preference_key)?
                .ok_or(Error::Invalid("Retained thread watcher has no preference"))?;
            if !preference.preference.mode.follows() {
                return Err(Error::Invalid("Retained thread watcher is not active"));
            }
        }
        Kind::Preferences => {
            let _: Subscription = serde_json::from_value(value.clone())?;
        }
        Kind::Discussions if key.contains("/preferences/") => {
            let _: ThreadSubscription = serde_json::from_value(value.clone())?;
        }
        Kind::Discussions if key.contains("/pending-follows/") => {
            let cutoff: u64 = serde_json::from_value(value.clone())?;
            crate::cells::repository::validate_number(cutoff)?;
            let (_, pending) = tail
                .split_once("/pending-follows/")
                .ok_or(Error::Invalid("Retained pending follow key is invalid"))?;
            if !pending.starts_with(&format!("{:016x}/", !cutoff)) {
                return Err(Error::Invalid(
                    "Retained pending follow cutoff is inconsistent",
                ));
            }
            let (discussion, _) = tail
                .split_once("/pending-follows/")
                .ok_or(Error::Invalid("Retained pending follow key is invalid"))?;
            let source_key = format!("{}{pending}", Kind::FollowOutbox.prefix());
            let event = context
                .document::<OriginalEvent>(&source_key)?
                .ok_or(Error::Invalid(
                    "Retained pending follow has no outbox source",
                ))?;
            event.validate(Kind::FollowOutbox, &source_key)?;
            if event.target.subject().key() != discussion
                || event.follow.map(|follow| follow.activity) != Some(cutoff)
            {
                return Err(Error::Invalid(
                    "Retained pending follow belongs to another source",
                ));
            }
        }
        Kind::Chronology => {
            let source: Subject = serde_json::from_value(value.clone())?;
            crate::cells::repository::validate_number(source.number)?;
            let (owner, position) = tail
                .split_once('/')
                .ok_or(Error::Invalid("Retained subscription index is invalid"))?;
            let original_key = format!(
                "{}{}/preferences/{owner}",
                Kind::Discussions.prefix(),
                source.key()
            );
            let current = context
                .document::<ThreadSubscription>(&original_key)?
                .ok_or(Error::Invalid(
                    "Retained subscription index has no preference",
                ))?;
            let origin = current
                .origin
                .filter(|_| current.preference.mode.follows())
                .ok_or(Error::Invalid("Retained subscription index is not active"))?;
            let kind = match source.kind {
                SubjectKind::Issue => "issue",
                SubjectKind::Pull => "pull",
            };
            let reason = match origin.reason {
                SubscriptionReason::Manual => "manual",
                SubscriptionReason::Participation => "participation",
                SubscriptionReason::Mention => "mention",
                SubscriptionReason::Assignment => "assignment",
                SubscriptionReason::Unknown => "unknown",
            };
            if position
                != format!(
                    "{kind}/{reason}/{:016x}/{}",
                    origin.subscribed_at_ms,
                    source.key()
                )
            {
                return Err(Error::Invalid(
                    "Retained subscription index disagrees with its preference",
                ));
            }
        }
        Kind::FollowOutbox | Kind::MentionOutbox => {
            let event: OriginalEvent = serde_json::from_value(value.clone())?;
            event.validate(kind, key)?;
            if let Some(follow) = event.follow {
                let pending = format!(
                    "{}{}/pending-follows/{:016x}/{:032x}",
                    Kind::Discussions.prefix(),
                    event.target.subject().key(),
                    !follow.activity,
                    !follow.event.as_u128()
                );
                if context.document::<u64>(&pending)? != Some(follow.activity) {
                    return Err(Error::Invalid(
                        "Retained follow outbox has no matching pending marker",
                    ));
                }
            }
            let authority = actor(context, key, &event.actor)?;
            let reviewers = event
                .reviewers
                .iter()
                .map(|identity| mapped(context, &old_hash(identity)?))
                .collect::<Result<Vec<_>>>()?;
            let event = mentions::Event {
                id: event.id,
                target: event.target,
                version: event.version,
                actor: event.actor,
                authority,
                created_at_ms: event.created_at_ms,
                previous: event.previous,
                current: event.current,
                reviewers,
                assignees: event.assignees,
                watch: event.watch.map(|watch| {
                    let _ = watch.before;
                    mentions::Watch::default()
                }),
                follow: event.follow,
                transfer_origin: event.transfer_origin,
            };
            converted = serde_json::to_value(event)?;
        }
        Kind::Releases if tail.starts_with("outbox/") => {
            let event: OriginalRelease = serde_json::from_value(value.clone())?;
            event.validate(key)?;
            let authority = actor(context, key, &event.publisher)?;
            // UUID ordering differs from the source hashes. Restart the same
            // publication identity; Directory delivery and mail receipts dedup it.
            let _ = event.before;
            converted = serde_json::to_value(ReleaseEvent {
                sequence: event.sequence,
                number: event.number,
                id: event.id,
                publisher: event.publisher,
                authority,
                published_at_ms: event.published_at_ms,
                before: None,
            })?;
        }
        Kind::Releases if tail == "sequence" || tail.starts_with("published/") => {
            let sequence: u64 = serde_json::from_value(value.clone())?;
            if sequence > crate::cells::repository::MAX_NUMBER {
                return Err(Error::Invalid("Retained release sequence is invalid"));
            }
            if let Some(number) = tail.strip_prefix("published/") {
                let number = u64::from_str_radix(number, 16)
                    .map_err(|_| Error::Invalid("Retained release key is invalid"))?;
                crate::cells::repository::validate_number(number)?;
                if tail != format!("published/{number:016x}") {
                    return Err(Error::Invalid("Retained release key is invalid"));
                }
            }
        }
        Kind::Releases if tail.starts_with("active/") => {
            let hash = tail
                .strip_prefix("active/")
                .ok_or(Error::Invalid("Retained release watcher is invalid"))?;
            let preference = context
                .document::<Subscription>(&format!("{}{hash}", Kind::Preferences.prefix()))?
                .ok_or(Error::Invalid("Retained release watcher has no preference"))?;
            if !preference.preference.releases || preference.releases_after.is_none() {
                return Err(Error::Invalid("Retained release watcher is not active"));
            }
        }
        Kind::Releases if !tail.starts_with("active/") => {
            return Err(Error::Invalid("Unknown retained release watch key"));
        }
        _ => (),
    }
    Ok((target, converted))
}
