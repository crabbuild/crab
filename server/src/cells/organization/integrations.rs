use super::*;
use crate::cells::repository::integrations::{Provider, Reviewer};

const KEY: &str = "organization/v2/integrations";

#[derive(Deserialize, Serialize, PartialEq)]
pub(crate) struct Entry {
    pub id: Uuid,
    pub name: String,
    pub provider: Provider,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<Reviewer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policies: Vec<String>,
    pub revision: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<Uuid>,
    #[serde(default)]
    pub version: u64,
}

const PROVIDERS: &str = "organization/v2/providers";

#[derive(Deserialize, Serialize, Clone, PartialEq)]
pub(crate) struct Account {
    pub id: Uuid,
    pub version: u64,
    #[serde(flatten)]
    pub identity: Identity,
}

#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Identity {
    Github(GithubApp),
    Token {
        provider: Provider,
        name: String,
        endpoint: Option<String>,
    },
}

impl Identity {
    fn same_scope(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Github(a), Self::Github(b)) => {
                a.app_id == b.app_id && a.installation == b.installation
            }
            _ => self == other,
        }
    }
}

#[derive(Deserialize, Serialize, Clone, PartialEq)]
pub(crate) struct GithubApp {
    pub app_id: u64,
    pub installation: u64,
    pub account: String,
    pub slug: String,
    pub actions: bool,
    pub checks: bool,
}

pub(crate) struct Providers;

impl Read for Providers {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 803;
    type Input = ();
    type Output = Vec<Account>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        Ok(context.document(PROVIDERS)?.unwrap_or_default())
    }
}

fn credential(id: Uuid) -> String {
    format!("organization/v2/credentials/{id}")
}

pub(crate) struct Credential;

impl Read for Credential {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 804;
    type Input = Uuid;
    type Output = Option<(Account, String)>;

    fn execute(context: &mut Transaction<'_>, id: Uuid) -> Result<Self::Output> {
        let app = Providers::execute(context, ())?
            .into_iter()
            .find(|a| a.id == id);
        Ok(app.zip(context.document(&credential(id))?))
    }
}

pub(crate) struct List;

impl Read for List {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 801;
    type Input = ();
    type Output = Vec<Entry>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        Ok(context.document(KEY)?.unwrap_or_default())
    }
}

pub(crate) struct Configuration;

impl Read for Configuration {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 802;
    type Input = Uuid;
    type Output = Option<String>;

    fn execute(context: &mut Transaction<'_>, id: Uuid) -> Result<Self::Output> {
        context.document(&format!("{KEY}/{id}"))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Change {
    pub actor: Uuid,
    pub action: Action,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Authorization {
    Public,
    Existing { id: Uuid, version: u64 },
    Create(Box<(Account, String)>),
}

impl Authorization {
    pub(crate) fn id(&self) -> Option<Uuid> {
        match self {
            Self::Public => None,
            Self::Existing { id, .. } => Some(*id),
            Self::Create(pair) => Some(pair.0.id),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Action {
    Add(Entry, String, Authorization),
    Connect(Account, String),
    Rotate(Account, String),
    Revoke {
        id: Uuid,
        expected: u64,
        jobs: Vec<Uuid>,
    },
    Remove(Uuid),
    Update {
        id: Uuid,
        expected: u64,
        name: String,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Outcome {
    Saved,
    Conflict,
    Invalid,
}

fn insert_account(
    context: &mut Transaction<'_>,
    mut accounts: Vec<Account>,
    account: Account,
    sealed: &str,
) -> Result<bool> {
    if accounts.len() >= 32
        || account.id.is_nil()
        || account.version != 0
        || accounts.iter().any(|a| {
            a.id == account.id
                || (matches!(a.identity, Identity::Github(_))
                    && a.identity.same_scope(&account.identity))
        })
        || context
            .document::<bool>(&format!("{PROVIDERS}/retired/{}", account.id))?
            .is_some()
    {
        return Ok(false);
    }
    context.put_document(&credential(account.id), &sealed)?;
    accounts.push(account);
    context.put_document(PROVIDERS, &accounts)?;
    Ok(true)
}

pub(crate) struct Edit;

impl Mutation for Edit {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 801;
    type Input = Change;
    type Output = Outcome;

    fn execute(context: &mut Transaction<'_>, input: Change) -> Result<MutationResult<Outcome>> {
        use MutationResult::{Rejected, Success};
        let mut entries = List::execute(context, ())?;
        let retired = |id| format!("{KEY}/retired/{id}");
        let invalid_name = |name: &str| {
            name.is_empty()
                || name.chars().count() > 100
                || name.trim() != name
                || name.chars().any(char::is_control)
        };
        match input.action {
            Action::Connect(app, sealed) => {
                let apps = Providers::execute(context, ())?;
                if apps.contains(&app) {
                    return Ok(Success(Outcome::Saved));
                }
                if !insert_account(context, apps, app, &sealed)? {
                    return Ok(Rejected(Outcome::Conflict));
                }
            }
            Action::Rotate(app, sealed) => {
                let mut apps = Providers::execute(context, ())?;
                let Some(old) = apps.iter_mut().find(|a| {
                    a.id == app.id
                        && a.identity.same_scope(&app.identity)
                        && a.version < MAX_VERSION
                        && a.version + 1 == app.version
                }) else {
                    return Ok(Rejected(Outcome::Conflict));
                };
                // Invalidate tests and edits in flight under the previous key.
                // The attachment revision and the pinned target do not change.
                for entry in entries
                    .iter_mut()
                    .filter(|entry| entry.authorization == Some(app.id))
                {
                    if entry.version >= MAX_VERSION {
                        return Ok(Rejected(Outcome::Conflict));
                    }
                    entry.version += 1;
                }
                context.put_document(&credential(app.id), &sealed)?;
                *old = app;
                context.put_document(PROVIDERS, &apps)?;
            }
            Action::Revoke { id, expected, jobs } => {
                let mut apps = Providers::execute(context, ())?;
                let Some(index) = apps
                    .iter()
                    .position(|a| a.id == id && a.version == expected)
                else {
                    return Ok(Rejected(Outcome::Conflict));
                };
                // Never remove a job added after the owner reviewed the dependency list.
                let affected = entries
                    .iter()
                    .filter(|e| e.authorization == Some(id))
                    .map(|e| e.id);
                if !affected.eq(jobs.iter().copied()) {
                    return Ok(Rejected(Outcome::Conflict));
                }
                for job in jobs {
                    context.put_document(&retired(job), &true)?;
                    context.delete_document(&format!("{KEY}/{job}"))?;
                }
                entries.retain(|e| e.authorization != Some(id));
                apps.remove(index);
                context.put_document(PROVIDERS, &apps)?;
                context.put_document(&format!("{PROVIDERS}/retired/{id}"), &true)?;
                context.delete_document(&credential(id))?;
            }
            Action::Add(entry, sealed, authorization) => {
                let id = entry.id;
                if entries.contains(&entry) {
                    return Ok(Success(Outcome::Saved));
                }
                if entries
                    .iter()
                    .any(|item| item.id == id || item.name.eq_ignore_ascii_case(&entry.name))
                    || context.document::<bool>(&retired(id))?.is_some()
                {
                    return Ok(Rejected(Outcome::Conflict));
                }
                if entries.len() >= 32
                    || id.is_nil()
                    || entry.version != 0
                    || invalid_name(&entry.name)
                {
                    return Ok(Rejected(Outcome::Invalid));
                }
                // Commit the first job and credential together. Failed or replayed
                // setup requests must never leave a second account behind.
                if entry.authorization != authorization.id() {
                    return Ok(Rejected(Outcome::Invalid));
                }
                let valid = match authorization {
                    Authorization::Public => true,
                    Authorization::Existing { id, version } => Providers::execute(context, ())?
                        .iter()
                        .any(|a| a.id == id && a.version == version),
                    Authorization::Create(pair) => {
                        let (account, secret) = *pair;
                        let accounts = Providers::execute(context, ())?;
                        insert_account(context, accounts, account, &secret)?
                    }
                };
                if !valid {
                    return Ok(Rejected(Outcome::Conflict));
                }
                context.put_document(&format!("{KEY}/{id}"), &sealed)?;
                entries.push(entry);
            }
            Action::Update { id, expected, name } => {
                if invalid_name(&name) {
                    return Ok(Rejected(Outcome::Invalid));
                }
                if entries
                    .iter()
                    .any(|e| e.id != id && e.name.eq_ignore_ascii_case(&name))
                {
                    return Ok(Rejected(Outcome::Conflict));
                }
                let Some(entry) = entries
                    .iter_mut()
                    .find(|e| e.id == id && e.version == expected)
                else {
                    return Ok(Rejected(Outcome::Conflict));
                };
                if expected >= MAX_VERSION {
                    return Ok(Rejected(Outcome::Conflict));
                }
                entry.version = expected + 1;
                entry.name = name;
            }
            Action::Remove(id) => {
                let Some(index) = entries.iter().position(|entry| entry.id == id) else {
                    return Ok(if context.document::<bool>(&retired(id))?.is_some() {
                        Success(Outcome::Saved)
                    } else {
                        Rejected(Outcome::Conflict)
                    });
                };
                // An old repository attachment must never acquire a replacement job.
                context.put_document(&retired(id), &true)?;
                context.delete_document(&format!("{KEY}/{id}"))?;
                entries.remove(index);
            }
        }
        context.put_document(KEY, &entries)?;
        Ok(Success(Outcome::Saved))
    }
}
