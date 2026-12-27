use serde::{Deserialize, Serialize};
use sqlx_core::{query::query, query_scalar::query_scalar};
use uuid::Uuid;

use crate::catalog::{
    CatalogDocument, CatalogStore,
    audit::{Action, Entry, Position},
};

use super::{Billing, Error, write};
use crate::cells::billing::lifecycle::{Advance, Event, Page, Replay};

const PAGE_SIZE: usize = 64;

pub(super) async fn lock_lifecycle(
    organization: Uuid,
    tx: &mut sqlx_postgres::PgConnection,
) -> Result<(), Error> {
    query(
        "INSERT INTO crab_billing_catalog_cursors (organization) VALUES ($1)
           ON CONFLICT (organization) DO NOTHING",
    )
    .bind(organization)
    .execute(&mut *tx)
    .await?;
    // A retirement page and a new baseline must see each other. A baseline
    // created after the page commits can reject its own retired epoch.
    query(
        "SELECT organization FROM crab_billing_catalog_cursors
           WHERE organization = $1 FOR SHARE",
    )
    .bind(organization)
    .fetch_one(tx)
    .await?;
    Ok(())
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Cursor {
    applied: Option<Position>,
    window: Option<Window>,
}

#[derive(Deserialize, Serialize)]
struct Window {
    head: Position,
    next: Option<Position>,
}

impl Billing {
    pub(super) async fn replay_repository_lifecycle(
        &self,
        catalog: &CatalogStore,
        snapshot: &CatalogDocument,
        organization: Uuid,
    ) -> Result<bool, Error> {
        query(
            "INSERT INTO crab_billing_catalog_cursors (organization) VALUES ($1)
               ON CONFLICT (organization) DO NOTHING",
        )
        .bind(organization)
        .execute(&self.pool)
        .await?;
        let previous: String =
            query_scalar("SELECT cursor FROM crab_billing_catalog_cursors WHERE organization = $1")
                .bind(organization)
                .fetch_one(&self.pool)
                .await?;
        let mut cursor: Cursor =
            serde_json::from_str(&previous).map_err(Error::LifecycleEncoding)?;
        let head = snapshot.organization_audit_start(organization);
        let anchor = cursor.applied;
        if cursor.window.is_none() && head == anchor {
            return Ok(true);
        }
        // A crash after capture must replay the original observation time,
        // even when the catalog has since moved on to a different head.
        if let Some(page) = self
            .read::<Replay>((organization, previous.clone()))
            .await?
        {
            self.project_lifecycle(organization, previous, page).await?;
            return Ok(false);
        }
        let head = head.ok_or(Error::Reconcile)?;
        if anchor.is_some_and(|position| head.revision < position.revision) {
            return Err(Error::Reconcile);
        }
        let window = cursor.window.get_or_insert(Window {
            head,
            next: Some(head),
        });
        if window.head.revision > head.revision {
            return Ok(false);
        }
        let mut events = Vec::new();
        for _ in 0..PAGE_SIZE {
            if window.next == anchor {
                break;
            }
            let position = window.next.ok_or(Error::Reconcile)?;
            if anchor.is_some_and(|anchor| position.revision <= anchor.revision) {
                return Err(Error::Reconcile);
            }
            let entry = catalog
                .organization_audit_entry(snapshot, organization, position)
                .await
                .map_err(Error::AssetCatalog)?;
            window.next = entry.previous;
            if !entry.lifecycle.is_empty() {
                events.push(normalize(entry)?);
            }
        }
        if window.next == anchor {
            cursor.applied = Some(window.head);
            cursor.window = None;
        }
        let captured = cursor.applied == Some(head) && cursor.window.is_none();
        let next = serde_json::to_string(&cursor).map_err(Error::LifecycleEncoding)?;
        let Some(observed_ms) = write::<Advance>(
            &self.cells,
            (organization, previous.clone(), next.clone(), events.clone()),
        )
        .await?
        .output
        else {
            return Ok(false);
        };
        let applied = self
            .project_lifecycle(
                organization,
                previous,
                Page {
                    next,
                    events,
                    observed_ms,
                },
            )
            .await?;
        Ok(applied && captured)
    }

    async fn project_lifecycle(
        &self,
        organization: Uuid,
        previous: String,
        page: Page,
    ) -> Result<bool, Error> {
        let Page {
            next,
            events,
            observed_ms,
        } = page;
        let mut tx = self.pool.begin().await?;
        // Audit links run newest to oldest. A retirement is keyed by its exact
        // outgoing epoch, so seeing a restoration first cannot retire it.
        let advanced = query(
            "UPDATE crab_billing_catalog_cursors SET cursor = $2
                              WHERE organization = $1 AND cursor = $3",
        )
        .bind(organization)
        .bind(next)
        .bind(previous)
        .execute(&mut *tx)
        .await?;
        if advanced.rows_affected() != 1 {
            return Ok(false);
        }
        for event in events {
            save_lifecycle(organization, event, observed_ms, &mut tx).await?;
        }
        tx.commit().await?;
        Ok(true)
    }
}

fn normalize(entry: Entry) -> Result<Event, Error> {
    let action = match entry.action {
        Action::Deleted => "deleted",
        Action::Restored => "restored",
        Action::TransferredOut => "transferred_out",
        Action::TransferredIn => "transferred_in",
        _ => return Err(Error::Reconcile),
    };
    Ok(Event {
        action: action.into(),
        event: entry.position.id,
        revision: i64::try_from(entry.position.revision).map_err(|_| Error::Reconcile)?,
        recorded_ms: i64::try_from(entry.occurred_at_ms).map_err(|_| Error::Reconcile)?,
        affected: entry
            .lifecycle
            .into_iter()
            .map(|row| (row.0, i64::from(row.1)))
            .collect(),
    })
}

async fn save_lifecycle(
    organization: Uuid,
    entry: Event,
    observed_ms: i64,
    tx: &mut sqlx_postgres::PgConnection,
) -> Result<(), Error> {
    let action = entry.action.as_str();
    let event = entry.event;
    let (repositories, epochs): (Vec<_>, Vec<_>) = entry.affected.into_iter().unzip();
    let rows = query(
        "INSERT INTO crab_billing_repository_lifecycle AS saved
            (organization, repository, ownership_epoch, action, event, catalog_revision, recorded_at_ms, observed_by_ms)
         SELECT $1::uuid, affected.repository, affected.epoch, $2::text, $3::uuid, $4::bigint, $5::bigint, $8::bigint
           FROM UNNEST($6::uuid[], $7::bigint[]) AS affected(repository, epoch)
         ON CONFLICT (organization, repository, ownership_epoch, action) DO UPDATE SET event = EXCLUDED.event
         WHERE (saved.event, saved.catalog_revision, saved.recorded_at_ms)
             = (EXCLUDED.event, EXCLUDED.catalog_revision, EXCLUDED.recorded_at_ms)",
    ).bind(organization).bind(action).bind(event)
        .bind(entry.revision)
        .bind(entry.recorded_ms)
        .bind(&repositories).bind(&epochs).bind(observed_ms).execute(&mut *tx).await?;
    if rows.rows_affected() != repositories.len() as u64 {
        return Err(Error::Reconcile);
    }
    if matches!(action, "deleted" | "transferred_out") {
        query(
            "WITH affected AS (SELECT * FROM UNNEST($3::uuid[], $4::bigint[]) AS repo(repository, epoch)),
             assets AS (
                 UPDATE crab_billing_asset_baselines AS baseline SET retirement_event = $2
                 FROM affected WHERE baseline.repository = affected.repository
                   AND baseline.ownership_epoch = affected.epoch AND baseline.organization = $1
                   AND baseline.retirement_event IS NULL
             )
             UPDATE crab_billing_payload_baselines AS baseline SET retirement_event = $2
             FROM affected WHERE baseline.repository = affected.repository
               AND baseline.ownership_epoch = affected.epoch AND baseline.organization = $1
               AND baseline.retirement_event IS NULL",
        ).bind(organization).bind(event).bind(&repositories).bind(&epochs).execute(tx).await?;
    }
    Ok(())
}
