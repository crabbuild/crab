use serde::{Deserialize, Serialize};
use sqlx_core::{query::query, query_scalar::query_scalar};
use uuid::Uuid;

use crate::catalog::{
    CatalogDocument, CatalogStore,
    audit::{Action, Entry, Position},
};

use super::{Billing, Error, write};
pub(super) use crate::cells::billing::lifecycle::Scope;
use crate::cells::billing::lifecycle::{Advance, Event, Head, List, Record, Replay};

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

pub(super) struct History {
    pub(super) rows: Vec<Record>,
    pub(super) cursor: String,
}

impl History {
    pub(super) fn epoch(&self, repository: Uuid, epoch: i64) -> &[Record] {
        let begin = self
            .rows
            .partition_point(|r| (r.repository, r.ownership_epoch) < (repository, epoch));
        let end = self
            .rows
            .partition_point(|r| (r.repository, r.ownership_epoch) <= (repository, epoch));
        &self.rows[begin..end]
    }

    pub(super) fn deletion(&self, before: i64, at: u64) -> Result<Option<&Record>, Error> {
        let at = i64::try_from(at / 1000 * 1000).map_err(|_| Error::Reconcile)?;
        Ok(self
            .rows
            .iter()
            .filter(|r| {
                r.ownership_epoch < before && r.action == "deleted" && r.recorded_at_ms == at
            })
            .max_by_key(|r| r.revision))
    }

    pub(super) fn predecessor(
        &self,
        repo: Uuid,
        epoch: i64,
        deleted: Uuid,
    ) -> Option<(&Record, &Record)> {
        let restored = self
            .epoch(repo, epoch)
            .iter()
            .find(|r| r.action == "restored")?;
        let lower = self.rows.partition_point(|r| r.repository < repo);
        let upper = self.rows.partition_point(|r| r.repository <= repo);
        let prior = self.rows[lower..upper]
            .iter()
            .filter(|r| r.revision < restored.revision)
            .max_by_key(|r| r.revision)?;
        (prior.action == "deleted" && prior.event == deleted).then_some((prior, restored))
    }

    pub(super) fn encoded(&self) -> Result<String, Error> {
        serde_json::to_string(&self.rows).map_err(Error::LifecycleEncoding)
    }

    pub(super) fn caught_up(&self, head: Option<Position>) -> Result<bool, Error> {
        let cursor: Cursor =
            serde_json::from_str(&self.cursor).map_err(Error::LifecycleEncoding)?;
        Ok(cursor.window.is_none() && cursor.applied == head)
    }
}

impl Billing {
    pub(super) async fn lifecycle(&self, scope: Scope) -> Result<History, Error> {
        let mut batch = self.read::<List>((scope, None)).await?;
        let mut rows = Vec::new();
        loop {
            let full = batch.rows.len() == crate::cells::billing::webhooks::PAGE;
            rows.append(&mut batch.rows);
            if !full {
                return Ok(History {
                    rows,
                    cursor: batch.cursor,
                });
            }
            let last = rows.last().ok_or(Error::Reconcile)?;
            let after = (last.repository, last.ownership_epoch, last.action.clone());
            let next = self.read::<List>((scope, Some(after))).await?;
            // A new audit page can sort before our last repository. Retry
            // the entire read instead of publishing a torn inventory.
            if next.cursor != batch.cursor {
                return Err(Error::Reconcile);
            }
            batch = next;
        }
    }

    pub(super) async fn replay_repository_lifecycle(
        &self,
        catalog: &CatalogStore,
        snapshot: &CatalogDocument,
        organization: Uuid,
    ) -> Result<bool, Error> {
        let previous = self.read::<Head>(organization).await?;
        let mut cursor: Cursor =
            serde_json::from_str(&previous).map_err(Error::LifecycleEncoding)?;
        let head = snapshot.organization_audit_start(organization);
        let anchor = cursor.applied;
        if cursor.window.is_none() && head == anchor {
            return self.project_lifecycle(organization, &previous).await;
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
        if write::<Advance>(&self.cells, (organization, previous, next.clone(), events))
            .await?
            .output
            .is_none()
        {
            return Ok(false);
        }
        let applied = self.project_lifecycle(organization, &next).await?;
        Ok(applied && captured)
    }

    async fn project_lifecycle(&self, organization: Uuid, head: &str) -> Result<bool, Error> {
        // Only the inventory projection has a SQL watermark. A restore can
        // leave it several pages behind the durable Cellar audit cursor.
        let previous:String=query_scalar("SELECT COALESCE((SELECT cursor FROM crab_billing_catalog_cursors WHERE organization=$1),'{}')")
            .bind(organization).fetch_one(&self.pool).await?;
        if previous == head {
            return Ok(true);
        }
        let page = self
            .read::<Replay>((organization, previous.clone()))
            .await?
            .ok_or(Error::Reconcile)?;
        let mut tx = self.pool.begin().await?;
        if previous == "{}" {
            query("INSERT INTO crab_billing_catalog_cursors(organization) VALUES($1) ON CONFLICT DO NOTHING")
                .bind(organization).execute(&mut *tx).await?;
        }
        // Audit links run newest to oldest. A retirement is keyed by its exact
        // outgoing epoch, so seeing a restoration first cannot retire it.
        let advanced = query(
            "UPDATE crab_billing_catalog_cursors SET cursor = $2
                              WHERE organization = $1 AND cursor = $3",
        )
        .bind(organization)
        .bind(&page.next)
        .bind(previous)
        .execute(&mut *tx)
        .await?;
        if advanced.rows_affected() != 1 {
            return Ok(false);
        }
        for event in page.events {
            if matches!(event.action.as_str(), "deleted" | "transferred_out") {
                retire(organization, event, &mut tx).await?;
            }
        }
        tx.commit().await?;
        Ok(page.next == head)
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

async fn retire(
    organization: Uuid,
    entry: Event,
    tx: &mut sqlx_postgres::PgConnection,
) -> Result<(), Error> {
    let event = entry.event;
    let (repositories, epochs): (Vec<_>, Vec<_>) = entry.affected.into_iter().unzip();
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
    Ok(())
}
