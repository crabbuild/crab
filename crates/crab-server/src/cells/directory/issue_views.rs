use super::{
    CLASS, Error, IdentityKey, LookupAccounts, MAX_VERSION, Mutation, MutationResult, Read, Result,
    Transaction, accounts, advance,
};
use crate::cells::repository::search::{
    Query,
    index::{Direction, Sort},
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Icon {
    #[default]
    Bookmark,
    Bug,
    CircleDot,
    ClipboardList,
    ListChecks,
    Inbox,
    Flag,
    Star,
    Target,
    Rocket,
    Lightbulb,
    Flame,
    Zap,
    Calendar,
    GitPullRequest,
    Layers,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct View {
    pub id: Uuid,
    pub name: String,
    // Existing account documents predate icon choices; their view stays a bookmark.
    #[serde(default)]
    pub icon: Icon,
    pub query: String,
    pub sort: Sort,
    pub direction: Direction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout: Option<Layout>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Layout {
    mode: Mode,
    group: Group,
    hidden: Vec<Column>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    List,
    Tree,
    Table,
    Board,
    Timeline,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
enum Group {
    None,
    State,
    Type,
    Parent,
    Author,
    Assignees,
    Labels,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
enum Column {
    State,
    Assignees,
    Labels,
    Type,
    Parent,
    Progress,
    Author,
    Opened,
    Comments,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Collection {
    pub version: u64,
    pub items: Vec<View>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    pub version: u64,
    pub items: Vec<View>,
}

impl Update {
    pub(crate) fn apply(self, current: Collection) -> Result<Outcome> {
        self.validate().map_err(Error::Invalid)?;
        // Exact retries recover lost replies. Keep the empty collection's version
        // after deletion so an older save cannot recreate a removed view.
        if current.items == self.items
            && (current.version == self.version || current.version == self.version + 1)
        {
            return Ok(Outcome::Saved(current));
        }
        if current.version != self.version {
            return Ok(Outcome::Conflict);
        }
        let version = current
            .version
            .checked_add(1)
            .filter(|v| *v <= MAX_VERSION)
            .ok_or(Error::Invalid("Issue view version limit reached"))?;
        Ok(Outcome::Saved(Collection {
            version,
            items: self.items,
        }))
    }

    pub(crate) fn validate(&self) -> std::result::Result<(), &'static str> {
        if self.version > MAX_VERSION || self.items.len() > 24 {
            return Err("Save up to 24 issue views with a valid version");
        }
        let mut ids = HashSet::new();
        for view in &self.items {
            if view.id.is_nil() || !ids.insert(view.id) {
                return Err("Issue views require unique, nonempty IDs");
            }
            if view.name.is_empty()
                || view.name.chars().count() > 80
                || view.name.trim() != view.name
                || view.name.chars().any(char::is_control)
            {
                return Err(
                    "View names require 1–80 characters without surrounding whitespace or controls",
                );
            }
            if let Some(layout) = &view.layout {
                let mut hidden = HashSet::new();
                if !layout.hidden.iter().all(|column| hidden.insert(column)) {
                    return Err("Hidden issue columns must be unique");
                }
            }
            Query::parse(Some(&view.query))?;
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Scope {
    pub identity: IdentityKey,
    pub repository: Uuid,
}

fn key(actor: Uuid, repository: Uuid) -> String {
    format!("issue-views/v1/{actor}/{repository}")
}

fn actor(context: &mut Transaction<'_>, identity: &IdentityKey) -> Result<Option<Uuid>> {
    Ok(LookupAccounts::execute(context, vec![identity.clone()])?
        .into_iter()
        .next()
        .flatten())
}

fn load(context: &mut Transaction<'_>, scope: &Scope) -> Result<Collection> {
    if scope.repository.is_nil() {
        return Err(Error::Invalid("Issue view repository is invalid"));
    }
    let Some(actor) = actor(context, &scope.identity)? else {
        return Ok(Collection::default());
    };
    Ok(context
        .document(&key(actor, scope.repository))?
        .unwrap_or_default())
}

pub(crate) struct ListViews;

impl Read for ListViews {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 35;
    type Input = Scope;
    type Output = Collection;

    fn execute(context: &mut Transaction<'_>, scope: Scope) -> Result<Collection> {
        load(context, &scope)
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Input {
    pub scope: Scope,
    pub update: Update,
}

#[derive(Deserialize, Serialize)]
pub(crate) enum Outcome {
    Saved(Collection),
    Conflict,
}

pub(crate) struct ReplaceViews;

impl Mutation for ReplaceViews {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 35;
    type Input = Input;
    type Output = Outcome;

    fn execute(context: &mut Transaction<'_>, input: Input) -> Result<MutationResult<Outcome>> {
        let current = load(context, &input.scope)?;
        let version = current.version;
        let Outcome::Saved(saved) = input.update.apply(current)? else {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        };
        if saved.version == version {
            return Ok(MutationResult::Success(Outcome::Saved(saved)));
        }
        let (actor, _) = accounts::ensure(context, &input.scope.identity)?;
        // Bounded names and the search language's 256-character query limit keep
        // all 24 views within the native 128 KiB document budget.
        context.put_document(&key(actor, input.scope.repository), &saved)?;
        advance(context)?;
        Ok(MutationResult::Success(Outcome::Saved(saved)))
    }
}
