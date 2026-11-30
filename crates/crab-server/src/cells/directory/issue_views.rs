use super::{
    CLASS, Error, MAX_VERSION, Mutation, MutationResult, Read, Result, Transaction, accounts,
    advance,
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
            Query::parse(Some(&view.query))?;
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Scope {
    pub account: Uuid,
    pub repository: Uuid,
}
fn key(actor: Uuid, repository: Uuid) -> String {
    format!("issue-views/v1/{actor}/{repository}")
}
fn load(context: &mut Transaction<'_>, scope: &Scope) -> Result<Collection> {
    // Require the captured account before even an empty/exact retry. Provider
    // claims cannot adopt another UUID's retained collection or enroll on read.
    accounts::require(context, scope.account)?;
    if scope.repository.is_nil() {
        return Err(Error::Invalid("Issue view repository is invalid"));
    }
    Ok(context
        .document(&key(scope.account, scope.repository))?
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
        input.update.validate().map_err(Error::Invalid)?;
        let current = load(context, &input.scope)?;
        // Exact retries recover lost replies. Keep the empty collection's version
        // after deletion so an older save cannot recreate a removed view.
        if current.items == input.update.items
            && (current.version == input.update.version
                || current.version == input.update.version + 1)
        {
            return Ok(MutationResult::Success(Outcome::Saved(current)));
        }
        if current.version != input.update.version {
            return Ok(MutationResult::Rejected(Outcome::Conflict));
        }
        let version = current
            .version
            .checked_add(1)
            .filter(|v| *v <= MAX_VERSION)
            .ok_or(Error::Invalid("Issue view version limit reached"))?;
        let saved = Collection {
            version,
            items: input.update.items,
        };
        // Bounded names and the search language's 256-character query limit keep
        // all 24 views within the native 128 KiB document budget.
        context.put_document(&key(input.scope.account, input.scope.repository), &saved)?;
        advance(context)?;
        Ok(MutationResult::Success(Outcome::Saved(saved)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cells::{
            Address,
            directory::{AccountsExist, GetDirectoryRevision, IdentityKey, RegisterAccounts},
        },
        tests::server as fixtures,
    };

    #[tokio::test(flavor = "multi_thread")]
    async fn unknown_accounts_cannot_read_or_replay_empty_views_and_never_enroll() {
        let server = fixtures::fixture().await;
        let client = server.cells().unwrap();
        client.initialize(Address::Directory).await.unwrap();
        let repository = Uuid::now_v7();
        let unknown = Uuid::now_v7();
        for account in [Uuid::nil(), unknown] {
            assert!(matches!(
                client
                    .query::<ListViews>(
                        Address::Directory,
                        None,
                        Scope {
                            account,
                            repository
                        },
                    )
                    .await,
                Err(Error::Invalid(_))
            ));
            // Version zero + empty items is already an exact retry of the
            // default collection; it must still require a registered owner.
            assert!(matches!(
                client
                    .command::<ReplaceViews>(
                        Address::Directory,
                        crate::app::mutation_identity().unwrap(),
                        Input {
                            scope: Scope {
                                account,
                                repository
                            },
                            update: Update {
                                version: 0,
                                items: vec![]
                            },
                        },
                    )
                    .await,
                Err(Error::Invalid(_))
            ));
        }
        assert_eq!(
            client
                .query::<AccountsExist>(Address::Directory, None, vec![unknown])
                .await
                .unwrap()
                .output,
            vec![false]
        );
        assert_eq!(
            client
                .query::<GetDirectoryRevision>(Address::Directory, None, ())
                .await
                .unwrap()
                .output,
            0
        );
        fixtures::close(&server).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn registered_accounts_keep_independent_view_collections_and_retry_versions() {
        let server = fixtures::fixture().await;
        let client = server.cells().unwrap();
        client.initialize(Address::Directory).await.unwrap();
        let accounts = client
            .command::<RegisterAccounts>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                vec![
                    IdentityKey {
                        issuer: "https://one.test".into(),
                        subject: "same-subject".into(),
                    },
                    IdentityKey {
                        issuer: "https://two.test".into(),
                        subject: "same-subject".into(),
                    },
                ],
            )
            .await
            .unwrap()
            .output;
        assert_ne!(accounts[0], accounts[1]);
        let repository = Uuid::now_v7();
        let original = View {
            id: Uuid::now_v7(),
            name: "First account view".into(),
            icon: Icon::Bookmark,
            query: "is:issue is:open".into(),
            sort: Sort::Updated,
            direction: Direction::Desc,
        };
        for _ in 0..2 {
            let Outcome::Saved(saved) = client
                .command::<ReplaceViews>(
                    Address::Directory,
                    crate::app::mutation_identity().unwrap(),
                    Input {
                        scope: Scope {
                            account: accounts[0],
                            repository,
                        },
                        update: Update {
                            version: 0,
                            items: vec![original.clone()],
                        },
                    },
                )
                .await
                .unwrap()
                .output
            else {
                panic!("view was not saved");
            };
            assert_eq!((saved.version, saved.items), (1, vec![original.clone()]));
        }
        let other = client
            .query::<ListViews>(
                Address::Directory,
                None,
                Scope {
                    account: accounts[1],
                    repository,
                },
            )
            .await
            .unwrap()
            .output;
        assert_eq!((other.version, other.items), (0, vec![]));
        let mut separate = original.clone();
        separate.name = "Second account view".into();
        let Outcome::Saved(saved) = client
            .command::<ReplaceViews>(
                Address::Directory,
                crate::app::mutation_identity().unwrap(),
                Input {
                    scope: Scope {
                        account: accounts[1],
                        repository,
                    },
                    update: Update {
                        version: 0,
                        items: vec![separate.clone()],
                    },
                },
            )
            .await
            .unwrap()
            .output
        else {
            panic!("second account view was not saved");
        };
        assert_eq!((saved.version, saved.items), (1, vec![separate]));
        let first = client
            .query::<ListViews>(
                Address::Directory,
                None,
                Scope {
                    account: accounts[0],
                    repository,
                },
            )
            .await
            .unwrap()
            .output;
        assert_eq!((first.version, first.items), (1, vec![original]));
        fixtures::close(&server).await;
    }
}
