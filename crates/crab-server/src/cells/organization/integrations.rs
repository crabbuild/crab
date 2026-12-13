use super::*;
use crate::cells::repository::integrations::{Provider, Reviewer};

const KEY: &str = "organization/v1/integrations";

#[derive(Deserialize, Serialize, PartialEq)]
pub(crate) struct Entry {
    pub id: Uuid,
    pub name: String,
    pub provider: Provider,
    pub label: String,
    // The reader App authenticates Crab. The publishing App in the label identifies the check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_app_id: Option<u64>,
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

const PROVIDERS: &str = "organization/v1/providers";

#[derive(Deserialize, Serialize, Clone, PartialEq)]
pub(crate) struct GithubApp {
    pub id: Uuid,
    pub app_id: u64,
    pub installation: u64,
    pub account: String,
    pub slug: String,
    pub actions: bool,
    pub checks: bool,
    pub version: u64,
}

pub(crate) struct Providers;
impl Read for Providers {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 803;
    type Input = ();
    type Output = Vec<GithubApp>;

    fn execute(context: &mut Transaction<'_>, (): ()) -> Result<Self::Output> {
        Ok(context.document(PROVIDERS)?.unwrap_or_default())
    }
}

fn credential(id: Uuid) -> String {
    format!("organization/v1/credentials/{id}")
}

pub(crate) struct Credential;
impl Read for Credential {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 804;
    type Input = Uuid;
    type Output = Option<(GithubApp, String)>;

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
pub(crate) enum Action {
    Add(Entry, String, Option<u64>),
    Connect {
        app: GithubApp,
        sealed: String,
        adopt: Option<(Uuid, u64, String)>,
    },
    Rotate(GithubApp, String),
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
        sealed: Option<String>,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Outcome {
    Saved,
    Conflict,
    Invalid,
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
            Action::Connect { app, sealed, adopt } => {
                let mut apps = Providers::execute(context, ())?;
                if apps.contains(&app) && adopt.is_none() {
                    return Ok(Success(Outcome::Saved));
                }
                if apps.len() >= 32 || app.id.is_nil() || app.version != 0 {
                    return Ok(Rejected(Outcome::Invalid));
                }
                if apps
                    .iter()
                    .any(|a| a.id == app.id || a.installation == app.installation)
                    || context
                        .document::<bool>(&format!("{PROVIDERS}/retired/{}", app.id))?
                        .is_some()
                {
                    return Ok(Rejected(Outcome::Conflict));
                }
                if let Some((id, expected, job)) = adopt {
                    let Some(entry) = entries
                        .iter_mut()
                        .find(|e| e.id == id && e.version == expected && e.authorization.is_none())
                    else {
                        return Ok(Rejected(Outcome::Conflict));
                    };
                    if expected >= MAX_VERSION {
                        return Ok(Rejected(Outcome::Conflict));
                    }
                    // Preserve the approved revision so adoption never changes repository pins.
                    entry.authorization = Some(app.id);
                    entry.version += 1;
                    context.put_document(&format!("{KEY}/{id}"), &job)?;
                }
                context.put_document(&credential(app.id), &sealed)?;
                apps.push(app);
                context.put_document(PROVIDERS, &apps)?;
            }
            Action::Rotate(app, sealed) => {
                let mut apps = Providers::execute(context, ())?;
                let Some(old) = apps.iter_mut().find(|a| {
                    a.id == app.id
                        && a.installation == app.installation
                        && a.app_id == app.app_id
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
            Action::Add(entry, sealed, expected) => {
                if let Some(id) = entry.authorization
                    && !Providers::execute(context, ())?
                        .iter()
                        .any(|app| app.id == id && Some(app.version) == expected)
                {
                    return Ok(Rejected(Outcome::Conflict));
                }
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
                context.put_document(&format!("{KEY}/{id}"), &sealed)?;
                entries.push(entry);
            }
            Action::Update {
                id,
                expected,
                name,
                sealed,
            } => {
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
                // Provider credential rotation cannot change the pinned job. Preserve
                // the attachment revision so repositories keep their approved target.
                if let Some(sealed) = sealed {
                    if entry.authorization.is_some() {
                        return Ok(Rejected(Outcome::Conflict));
                    }
                    context.put_document(&format!("{KEY}/{id}"), &sealed)?;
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
