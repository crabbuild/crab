use crate::{
    app::{self, Result},
    auth::Principal,
    cells::{
        Address,
        directory::{
            ActorSummary, CompleteHandles, LookupAccounts, ResolveHandles, validate_handle_prefix,
        },
        repository::{
            SearchInput,
            search::{
                Choice, Query,
                people::{self, Binding},
            },
        },
    },
    repository::Repository,
    server::Server,
};
use axum::Json;

pub(in crate::api) async fn resolve(
    server: &Server,
    principal: &Principal,
    input: &mut SearchInput,
) -> Result<()> {
    let query = Query::parse(input.query.as_deref()).map_err(app::Error::Invalid)?;
    let names = query.people();
    if names.is_empty() {
        input.people.clear();
        return Ok(());
    }
    let handles: Vec<_> = names
        .iter()
        .filter(|name| name.as_str() != "@me")
        .cloned()
        .collect();
    let resolved = if handles.is_empty() {
        Vec::new()
    } else {
        let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
        app::query_output(
            cells
                .query::<ResolveHandles>(Address::Directory, None, handles.clone())
                .await,
        )?
    };
    if resolved.len() != handles.len() {
        return Err(app::Error::CellContract(
            "People resolution returned an invalid result count",
        ));
    }
    let mut by_handle: std::collections::BTreeMap<_, _> =
        handles.into_iter().zip(resolved).collect();
    let team_users = query.review_team_users();
    let (handles, identities): (Vec<_>, Vec<_>) = team_users
        .iter()
        .filter_map(|name| Some((name.clone(), by_handle.get(name)?.as_ref()?.clone())))
        .unzip();
    let accounts = if identities.is_empty() {
        Vec::new()
    } else {
        let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
        app::query_output(
            cells
                .query::<LookupAccounts>(Address::Directory, None, identities)
                .await,
        )?
    };
    if accounts.len() != handles.len() {
        return Err(app::Error::CellContract(
            "Review team account lookup returned an invalid result count",
        ));
    }
    let accounts: std::collections::BTreeMap<_, _> = handles.into_iter().zip(accounts).collect();
    let actor = principal.identity();
    // All people predicates bind against one parsed union and Directory snapshot.
    input.people = names
        .into_iter()
        .map(|name| {
            let identity = if name == "@me" {
                actor
                    .as_ref()
                    .map(|actor| people::identity(&actor.issuer, &actor.subject))
                    .transpose()
                    .map_err(app::Error::Cell)?
            } else {
                by_handle
                    .remove(&name)
                    .flatten()
                    .map(|key| people::identity(&key.issuer, &key.subject))
                    .transpose()
                    .map_err(app::Error::Cell)?
            };
            let account = accounts.get(&name).copied().flatten();
            Ok(Binding {
                name,
                identity,
                account,
            })
        })
        .collect::<Result<_>>()?;
    Ok(())
}

#[derive(serde::Serialize)]
struct PersonOption {
    actor: ActorSummary,
    #[serde(flatten)]
    choice: Choice,
}

#[derive(serde::Serialize)]
pub(super) struct Options {
    items: Vec<PersonOption>,
    clear: Choice,
    #[serde(rename = "self")]
    current: Choice,
    truncated: bool,
}

pub(super) async fn options(
    server: &Server,
    principal: &Principal,
    repo: &Repository,
    query: &Query,
    search: &str,
    choose: impl Fn(&Query, Option<&str>) -> std::result::Result<Choice, &'static str>,
) -> Result<Json<Options>> {
    if search.chars().count() > 256 || search.chars().any(char::is_control) {
        return Err(app::Error::Invalid(
            "People search must contain at most 256 characters without controls",
        ));
    }
    let search = search.trim().to_ascii_lowercase();
    let prefix = search.strip_prefix('@').unwrap_or(&search);
    let mut items = Vec::new();
    let mut truncated = false;
    if validate_handle_prefix(prefix).is_ok() {
        let cells = server.cells().ok_or(app::Error::CellUnavailable)?;
        let matches = app::query_output(
            cells
                .query::<CompleteHandles>(Address::Directory, None, prefix.to_owned())
                .await,
        )?;
        truncated = matches.truncated;
        for actor in matches.items {
            items.push(PersonOption {
                choice: choose(query, Some(&actor.handle)).map_err(app::Error::Invalid)?,
                actor,
            });
        }
    }
    // Directory names are public choices, never grants. Recheck repository
    // access after the cross-authority read before returning its filter menu.
    app::membership(server, principal, repo).await?;
    Ok(Json(Options {
        items,
        clear: choose(query, None).map_err(app::Error::Invalid)?,
        current: choose(query, Some("@me")).map_err(app::Error::Invalid)?,
        truncated,
    }))
}
