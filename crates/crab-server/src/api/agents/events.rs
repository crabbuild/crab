//! Replay committed events from the journal. A live reader keeps one page and one wake.
use super::views::AgentEvent;
use super::*;
use crate::{
    api::read_admission,
    cells::agents::{Journal, Record},
};
use axum::{
    http::{HeaderMap, header},
    response::{Sse, sse::Event},
};
use std::{collections::HashMap, convert::Infallible, sync::Mutex, time::Duration};
use tokio::sync::watch;

type Records = std::iter::Skip<std::vec::IntoIter<Record>>;

// Signals carry no private payload or authority. A slow reader needs just
// one pending wake, since only the journal can advance its cursor.
#[derive(Default)]
pub(crate) struct EventSignals(Mutex<HashMap<Key, watch::Sender<()>>>);

impl EventSignals {
    fn subscribe(&self, key: Key) -> Result<watch::Receiver<()>> {
        let mut sessions = self.0.lock().map_err(|_| Error::CellUnavailable)?;
        // Only admitted streams subscribe. Prune dropped bodies before adding
        // another key, keeping the registry bounded by stream admission.
        sessions.retain(|_, signal| signal.receiver_count() != 0);
        Ok(sessions.entry(key).or_default().subscribe())
    }

    pub(super) fn notify(&self, key: Key) {
        if let Ok(sessions) = self.0.lock()
            && let Some(signal) = sessions.get(&key)
        {
            let _ = signal.send(());
        }
    }
}

impl Writer<'_> {
    pub(super) async fn records_after(
        &self,
        id: Uuid,
        source: &Source,
        log: Journal,
        after: usize,
    ) -> Result<Records> {
        let offset = log.archive.offset();
        let (start, records) = if after < offset {
            let page = log
                .archive
                .pages
                .iter()
                .find(|p| p.start <= after && p.end > after)
                .ok_or(Error::CellUnavailable)?;
            (
                page.start,
                self.read_page(id, source, log.deadline, page).await?,
            )
        } else {
            (offset, log.records)
        };
        Ok(records.into_iter().skip(after - start))
    }
}

#[derive(Deserialize)]
pub(super) struct Cursor {
    #[serde(default)]
    after: usize,
}

pub(super) async fn read(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Query(cursor): Query<Cursor>,
    headers: HeaderMap,
) -> Result<Response> {
    let writer = Writer::open(&server, &principal, owner.clone(), name.clone()).await?;
    writer.active(id).await?;
    let source = writer.source(id).await?;
    let mut after = cursor.after;
    if let Some(last) = headers.get("last-event-id") {
        after = after.max(
            last.to_str()
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or(Error::Invalid("Invalid event cursor"))?,
        );
    }
    let stream = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == "text/event-stream"));
    // Long-lived streams must leave the metadata reserve available to Git
    // and short reads, including a reconnect's snapshot and replay.
    let admission = if stream {
        read_admission::acquire_bulk(&server)
    } else {
        read_admission::acquire_metadata(&server)
    };
    let Ok(admission) = admission else {
        return Ok(read_admission::busy());
    };
    // Subscribe before the snapshot so a commit racing replay cannot be lost.
    let changes = stream
        .then(|| server.agent_events.subscribe(writer.key(id)))
        .transpose()?;
    let mut log = writer.conversation(id, &source).await?;
    let revision = log.revision();
    if after > revision {
        return Err(Error::Conflict);
    }
    let terminal = turn_ended(&log);
    // The journal already contains the inline tail. Only the final sealed
    // page is contiguous with it. SSE retains just its current page and
    // revalidates access between events.
    let tail = if !stream
        && log
            .archive
            .pages
            .last()
            .is_some_and(|p| p.start <= after && after < p.end)
    {
        std::mem::take(&mut log.records)
    } else {
        Vec::new()
    };
    let records = writer.records_after(id, &source, log, after).await?;
    let Some(changes) = changes else {
        let mut page = Vec::new();
        let mut remaining = 32 * 1024 - 256;
        for (i, r) in records.chain(tail).enumerate() {
            let item = AgentEvent::project(after + i + 1, &r)?;
            let size = serde_json::to_vec(&item)?.len() + 1;
            if size > remaining {
                break;
            }
            page.push(item);
            remaining -= size;
        }
        return Ok(
            Json(json!({"events":page,"next":after+page.len(),"last_seq":revision}))
                .into_response(),
        );
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let cancel = server.cancellation.clone();
    let live = Live {
        server,
        principal,
        owner,
        name,
        id,
        source,
        changes,
        after,
        revision,
        terminal,
        records,
    };
    let stream = futures_util::stream::unfold(live, move |mut live| {
        let cancel = cancel.clone();
        async move {
            let event = tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                () = tokio::time::sleep_until(deadline) => return None,
                event = live.next() => event?,
            };
            Some((Ok::<_, Infallible>(event), live))
        }
    });
    let response = (
        [
            ("cache-control", "no-store, no-transform"),
            ("x-accel-buffering", "no"),
        ],
        Sse::new(stream).keep_alive(Default::default()),
    )
        .into_response();
    Ok(read_admission::retain(response, admission))
}

fn turn_ended(log: &Journal) -> bool {
    matches!(log.status(), "completed" | "interrupted" | "waiting")
}

struct Live {
    server: Arc<Server>,
    principal: Principal,
    owner: String,
    name: String,
    id: Uuid,
    source: Source,
    changes: watch::Receiver<()>,
    after: usize,
    revision: usize,
    terminal: bool,
    records: Records,
}

impl Live {
    async fn next(&mut self) -> Option<Event> {
        loop {
            if self.after == self.revision {
                if self.terminal {
                    return None;
                }
                // A remote worker, lost mutation reply or catalog revocation
                // may not signal this process. Recheck the owner in either case.
                tokio::select! {
                    result = self.changes.changed() => result.ok()?,
                    () = tokio::time::sleep(Duration::from_secs(3)) => {}
                }
            }
            let writer = Writer::open(
                &self.server,
                &self.principal,
                self.owner.clone(),
                self.name.clone(),
            )
            .await
            .ok()?;
            if self.records.len() == 0 {
                let log = writer.conversation(self.id, &self.source).await.ok()?;
                self.revision = log.revision();
                if self.after > self.revision {
                    return None;
                }
                self.terminal = turn_ended(&log);
                self.records = writer
                    .records_after(self.id, &self.source, log, self.after)
                    .await
                    .ok()?;
            } else {
                // The original read does not authorize later buffered events.
                writer.permit(self.id, &self.source).await.ok()?;
            }
            if self.after == self.revision {
                continue;
            }
            // A gap must close the stream, never spin on the same page.
            let record = self.records.next()?;
            self.after += 1;
            return Event::default()
                .id(self.after.to_string())
                .json_data(AgentEvent::project(self.after, &record).ok()?)
                .ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_wakes_coalesce_during_replay_and_stay_session_scoped() {
        let signals = EventSignals::default();
        let key = Key {
            repository: Uuid::now_v7(),
            session: Uuid::now_v7(),
        };
        let sibling = Key {
            session: Uuid::now_v7(),
            ..key
        };
        let mut slow = signals.subscribe(key).unwrap();
        let mut fast = signals.subscribe(key).unwrap();
        let other = signals.subscribe(sibling).unwrap();
        for _ in 0..128 {
            signals.notify(key);
            assert!(fast.has_changed().unwrap());
            fast.borrow_and_update();
        }
        assert!(!other.has_changed().unwrap());
        assert!(slow.has_changed().unwrap());
        slow.borrow_and_update();
        assert!(!slow.has_changed().unwrap());
        drop((slow, fast));
        let _reader = signals.subscribe(sibling).unwrap();
        assert_eq!(signals.0.lock().unwrap().len(), 1);
    }
}
