use super::*;
use crate::cells::directory::{
    ActorSummary, CompleteHandles, LookupProfiles, notifications::filters::Author,
    validate_handle_prefix,
};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    prefix: String,
}

#[derive(Serialize)]
pub(super) struct Matches {
    items: Vec<ActorSummary>,
    truncated: bool,
}

pub(super) async fn complete(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Query(input): Query<Search>,
) -> Result<Json<Matches>> {
    crate::api::notifications::account(&server, &principal).await?;
    let prefix = input
        .prefix
        .trim()
        .trim_start_matches('@')
        .to_ascii_lowercase();
    validate_handle_prefix(&prefix).map_err(Error::Invalid)?;
    if prefix.is_empty() {
        return Ok(Json(Matches {
            items: Vec::new(),
            truncated: false,
        }));
    }
    let cells = server.cells().ok_or(Error::CellUnavailable)?;
    let result = app::query_output(
        cells
            .query::<CompleteHandles>(Address::Directory, None, prefix)
            .await,
    )?;
    crate::api::notifications::account(&server, &principal).await?;
    Ok(Json(Matches {
        items: result.items,
        truncated: result.truncated,
    }))
}

pub(super) struct BoundAuthor {
    pub account: Uuid,
    pub discussion: [u8; 32],
}

pub(super) async fn bind(
    server: &Server,
    viewer: &Uuid,
    author: Author,
) -> Result<Option<BoundAuthor>> {
    let account = match author {
        Author::Me => *viewer,
        Author::Actor(id) => {
            let cells = server.cells().ok_or(Error::CellUnavailable)?;
            let profiles = app::query_output(
                cells
                    .query::<LookupProfiles>(Address::Directory, None, vec![id])
                    .await,
            )?;
            match profiles.as_slice() {
                [Some(_)] => id,
                [None] => return Ok(None),
                _ => {
                    return Err(Error::CellContract(
                        "Author lookup returned an invalid result count",
                    ));
                }
            }
        }
    };
    let discussion =
        crate::cells::repository::search::people::account(account).map_err(Error::Cell)?;
    Ok(Some(BoundAuthor {
        account,
        discussion,
    }))
}
