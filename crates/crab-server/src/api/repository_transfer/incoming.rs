use std::{
    cmp::Reverse,
    collections::{BTreeSet, HashMap},
};

use axum::extract::Query;
use futures_util::{StreamExt, TryStreamExt};

use super::*;
use crate::cells::organization::teams::repository_access::ActorTeams;

const PAGE: usize = 20;
type Position = (i64, Uuid);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Parameters {
    before: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Page {
    items: Vec<View>,
    next: Option<String>,
}

fn position(offer: &Offer) -> Position {
    (offer.expires_at_ms, offer.id)
}

fn parse_position(value: &str) -> Result<Position> {
    let (time, id) = value
        .split_once(':')
        .and_then(|(time, id)| Some((time.parse::<i64>().ok()?, Uuid::parse_str(id).ok()?)))
        .filter(|(time, id)| *time > 0 && !id.is_nil())
        .ok_or(Error::Invalid("Repository transfer position is invalid"))?;
    Ok((time, id))
}

pub(super) async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Query(parameters): Query<Parameters>,
) -> Result<Json<Page>> {
    let actor = app::catalog_actor(&server, &principal).await?;
    let before = parameters
        .before
        .as_deref()
        .map(parse_position)
        .transpose()?;
    let catalog = server.catalog().ok_or(Error::NotFound)?;
    let (document, _) = catalog.load_snapshot().await.map_err(catalog_error)?;
    let mut rows = pending(&document, now()?, before).collect::<Vec<_>>();
    rows.sort_unstable_by_key(|(_, offer)| Reverse(position(offer)));
    let grants =
        access::organization_grants(&server, &principal, destinations(rows.iter().copied()))
            .await?;
    rows.retain(|(_, offer)| allowed(&offer.recipient, &actor, &grants));
    let scopes = tenant_scopes(&server, &actor, rows.iter().copied()).await?;
    let now = now()?;
    let mut visible = rows.into_iter().filter(|(record, offer)| {
        offer.available(record, now) && eligible(record, &offer.recipient, &scopes)
    });
    let items: Vec<_> = visible
        .by_ref()
        .take(PAGE)
        .map(|(record, offer)| View::new(record, offer, now, false, true))
        .collect();
    // A continuation is derived only from an offer visible to this recipient.
    let next = visible.next().and_then(|_| {
        items
            .last()
            .map(|item| format!("{}:{}", item.expires_at_ms, item.id))
    });
    app::catalog_actor(&server, &principal).await?;
    Ok(Json(Page { items, next }))
}

pub(in crate::api) async fn has_pending(server: &Server, principal: &Principal) -> Result<bool> {
    if !(principal.is_user() || principal.is_local()) {
        return Ok(false);
    }
    let Some(catalog) = server.catalog() else {
        return Ok(false);
    };
    let actor = app::catalog_actor(server, principal).await?;
    let (document, _) = catalog.load_snapshot().await.map_err(catalog_error)?;
    let mut offers = pending(&document, now()?, None).collect::<Vec<_>>();
    let mut personal = offers.iter().copied().filter(|(_, offer)| {
        matches!(&offer.recipient, Recipient::Account { authority } if *authority == actor.authority)
    });
    let scopes = tenant_scopes(server, &actor, personal.clone()).await?;
    let current_time = now()?;
    if personal.any(|(record, offer)| {
        offer.available(record, current_time) && eligible(record, &offer.recipient, &scopes)
    }) {
        app::catalog_actor(server, principal).await?;
        return Ok(true);
    }
    offers.retain(|(_, offer)| matches!(offer.recipient, Recipient::Organization { .. }));
    let grants =
        access::organization_grants(server, principal, destinations(offers.iter().copied()))
            .await?;
    offers.retain(|(_, offer)| allowed(&offer.recipient, &actor, &grants));
    let scopes = tenant_scopes(server, &actor, offers.iter().copied()).await?;
    let now = now()?;
    app::catalog_actor(server, principal).await?;
    Ok(offers.into_iter().any(|(record, offer)| {
        offer.available(record, now) && eligible(record, &offer.recipient, &scopes)
    }))
}

fn pending(
    catalog: &CatalogDocument,
    now: i64,
    before: Option<Position>,
) -> impl Iterator<Item = (&CatalogRecord, &Offer)> + Clone {
    catalog.repositories.iter().filter_map(move |record| {
        let offer = record.transfer.as_ref()?;
        (offer.available(record, now) && before.is_none_or(|before| position(offer) < before))
            .then_some((record, offer))
    })
}

fn destinations<'a>(
    offers: impl Iterator<Item = (&'a CatalogRecord, &'a Offer)>,
) -> HashMap<Uuid, bool> {
    offers
        .filter_map(|(_, offer)| match offer.recipient {
            Recipient::Organization { id } => Some((id, false)),
            Recipient::Account { .. } => None,
        })
        .collect()
}

fn allowed(
    recipient: &Recipient,
    actor: &AccountActor,
    grants: &HashMap<Uuid, ActorTeams>,
) -> bool {
    match recipient {
        Recipient::Account { authority } => *authority == actor.authority,
        Recipient::Organization { id } => grants.get(id).is_some_and(|grant| grant.owner),
    }
}

async fn tenant_scopes<'a>(
    server: &Server,
    actor: &AccountActor,
    offers: impl Iterator<Item = (&'a CatalogRecord, &'a Offer)>,
) -> Result<HashMap<Uuid, bool>> {
    // Resolve only offers that passed recipient authority. Otherwise an unrelated
    // tenant outage could disclose a hidden offer or poison this account's badge.
    let mut organizations = BTreeSet::new();
    for (record, offer) in offers {
        organizations.extend(record.organization_id());
        if let Recipient::Organization { id } = offer.recipient {
            organizations.insert(id);
        }
    }
    futures_util::stream::iter(organizations.into_iter().map(|organization| async move {
        let permitted = authorization::tenant_eligible(server, organization, actor).await?;
        Ok((organization, permitted))
    }))
    .buffer_unordered(8)
    .try_collect()
    .await
}

fn eligible(record: &CatalogRecord, recipient: &Recipient, scopes: &HashMap<Uuid, bool>) -> bool {
    record
        .organization_id()
        .is_none_or(|id| scopes.get(&id) == Some(&true))
        && match recipient {
            Recipient::Account { .. } => true,
            Recipient::Organization { id } => scopes.get(id) == Some(&true),
        }
}
