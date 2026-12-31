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
use tokio::{sync::watch, time::Instant};

type Records = std::iter::Skip<std::vec::IntoIter<Record>>;

// One replaceable snapshot per active session. Only journal reads can
// advance the cursor. A commit (None) supersedes any pending preview.
type Signal = Option<(usize, Arc<str>)>;

#[derive(Default)]
pub(crate) struct EventSignals(Mutex<HashMap<Key, watch::Sender<Signal>>>);

pub(super) struct Publisher {
    channel: watch::Sender<Signal>,
    after: usize,
    next: Instant,
}

impl Publisher {
    pub(super) fn publish(&mut self, text: &str) {
        if Instant::now() < self.next {
            return;
        }
        self.next = Instant::now() + Duration::from_millis(125);
        let Some(prefix) = super::disclosure::preview(text) else {
            return;
        };
        self.channel
            .send_replace(Some((self.after, Arc::from(prefix))));
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        // Cancellation can abandon a request before the next journal wake.
        self.channel.send_if_modified(|current| {
            if current.as_ref().is_some_and(|(seq, _)| *seq == self.after) {
                *current = None;
                return true;
            }
            false
        });
    }
}

impl EventSignals {
    fn channel(&self, key: Key) -> Result<watch::Sender<Signal>> {
        let mut sessions = self.0.lock().map_err(|_| Error::CellUnavailable)?;
        // Only admitted readers and in-flight workers retain a channel.
        sessions.retain(|_, signal| signal.receiver_count() != 0 || signal.sender_count() > 1);
        Ok(sessions.entry(key).or_default().clone())
    }

    fn subscribe(&self, key: Key) -> Result<watch::Receiver<Signal>> {
        let mut rx = self.channel(key)?.subscribe();
        if rx.borrow().is_some() {
            rx.mark_changed();
        }
        Ok(rx)
    }

    pub(super) fn publisher(&self, key: Key, after: usize) -> Option<Publisher> {
        Some(Publisher {
            channel: self.channel(key).ok()?,
            after,
            next: Instant::now(),
        })
    }

    pub(super) fn notify(&self, key: Key) {
        if let Ok(sessions) = self.0.lock()
            && let Some(signal) = sessions.get(&key)
        {
            signal.send_replace(None);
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
    #[serde(default)]
    preview: bool,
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
        preview: cursor.preview,
        refresh: Instant::now() + Duration::from_secs(3),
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
    changes: watch::Receiver<Signal>,
    preview: bool,
    refresh: Instant,
    after: usize,
    revision: usize,
    terminal: bool,
    records: Records,
}

impl Live {
    async fn next(&mut self) -> Option<Event> {
        loop {
            let mut preview = false;
            if self.after == self.revision {
                if self.terminal {
                    return None;
                }
                // A remote worker, lost mutation reply or catalog revocation
                // may not signal this process. Recheck the owner in either case.
                tokio::select! {
                    biased;
                    () = tokio::time::sleep_until(self.refresh) => {}
                    result = self.changes.changed() => {
                        result.ok()?;
                        if let Some((seq, _)) = &*self.changes.borrow_and_update() {
                            if *seq < self.after || (*seq == self.after && !self.preview) {
                                continue;
                            }
                            // A newer reservation may have overtaken its own wake.
                            // Replay it first, then reconsider the latest prefix.
                            preview = *seq == self.after;
                        }
                    }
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
            if preview {
                writer.permit(self.id, &self.source).await.ok()?;
                // Use the latest prefix if generation overtook authorization.
                // Leave a pending commit wake untouched for the next read.
                let latest = self.changes.borrow_and_update().clone();
                if let Some((seq, text)) = latest
                    && seq == self.after
                {
                    return Event::default()
                        .json_data(json!({"type":"preview","after":seq,"text":text.as_ref()}))
                        .ok();
                }
                self.changes.mark_changed();
                continue;
            }
            if self.records.len() == 0 {
                let log = writer.conversation(self.id, &self.source).await.ok()?;
                self.refresh = Instant::now() + Duration::from_secs(3);
                self.revision = log.revision();
                if self
                    .changes
                    .borrow()
                    .as_ref()
                    .is_some_and(|(seq, _)| *seq == self.revision && *seq > self.after)
                {
                    self.changes.mark_changed();
                }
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
    fn previews_coalesce_for_late_readers_and_clear_on_commit_or_drop() {
        let signals = EventSignals::default();
        let key = Key {
            repository: Uuid::now_v7(),
            session: Uuid::now_v7(),
        };
        let mut publisher = signals.publisher(key, 2).unwrap();
        publisher.publish("Hello");
        publisher.next = Instant::now() + Duration::from_secs(60);
        publisher.publish("Hello world");
        let mut reader = signals.subscribe(key).unwrap();
        assert!(reader.has_changed().unwrap());
        assert_eq!(*reader.borrow_and_update(), Some((2, Arc::from("Hello"))));
        signals.notify(key);
        assert!(reader.borrow_and_update().is_none());
        let mut next = signals.publisher(key, 4).unwrap();
        next.publish("Next");
        drop(publisher);
        assert_eq!(*reader.borrow_and_update(), Some((4, Arc::from("Next"))));
        drop(next);
        assert!(reader.borrow().is_none());
    }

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
