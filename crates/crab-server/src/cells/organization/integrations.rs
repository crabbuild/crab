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
    #[serde(default)]
    pub version: u64,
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
    Add(Entry, String),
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
            Action::Add(entry, sealed) => {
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
