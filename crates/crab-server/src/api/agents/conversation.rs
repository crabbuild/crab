use super::views::{AgentEvent, AgentSessionView};
use super::*;
use crate::cells::agents::{Change, Erase, History, Journal, Record, Update};
use axum::{
    extract::Query,
    http::{HeaderMap, header},
    response::{Sse, sse::Event},
};
use std::{convert::Infallible, time::Duration};

impl Writer<'_> {
    pub(super) fn key(&self, session: Uuid) -> Key {
        Key {
            repository: self.repo.id,
            session,
        }
    }

    pub(super) async fn history(&self, id: Uuid) -> Result<Journal> {
        let key = self.key(id);
        let input = (key, self.actor.clone(), self.repo.ownership_epoch);
        app::query_output(
            self.cell
                .client
                .query::<History>(Address::AgentSession(key), None, input)
                .await,
        )
    }

    pub(super) async fn update(
        &self,
        id: Uuid,
        attempt: Uuid,
        revision: usize,
        change: Change,
    ) -> Result<usize> {
        #[cfg(test)]
        super::tests::publication::before_checkpoint(self.repo.id, &change)?;
        let key = self.key(id);
        let input = Update {
            key,
            actor: self.actor.clone(),
            epoch: self.repo.ownership_epoch,
            attempt,
            revision,
            change,
        };
        app::command_output(
            self.cell
                .client
                .command::<Update>(Address::AgentSession(key), app::mutation_identity()?, input)
                .await,
        )?
        .ok_or(Error::Conflict)
    }

    async fn submit(&self, id: Uuid, revision: usize, change: Change) -> Result<Response> {
        self.active(id).await?;
        let source = self.source(id).await?;
        if self.permit(id, &source).await?.profile.execution.is_none() {
            return Err(Error::NotFound);
        }
        // Only a committed negative receipt lets the browser discard its
        // recovery ID. Transport failures can follow a successful write.
        let revision = match self.update(id, Uuid::nil(), revision, change).await {
            Err(Error::Conflict) => return Ok(crate::api::write::rejected(Error::Conflict)),
            result => result?,
        };
        Ok((
            StatusCode::ACCEPTED,
            Json(json!({"session_id":id,"revision":revision})),
        )
            .into_response())
    }

    pub(super) async fn records_after(
        &self,
        id: Uuid,
        source: &Source,
        log: Journal,
        after: usize,
    ) -> Result<std::iter::Skip<std::vec::IntoIter<Record>>> {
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

    pub(super) async fn conversation(&self, id: Uuid, source: &Source) -> Result<Journal> {
        let log = self.history(id).await?;
        if self.permit(id, source).await?.profile.execution.is_none() {
            return Err(Error::NotFound);
        }
        Ok(log)
    }

    pub(super) async fn session_view(&self, id: Uuid, source: Source) -> Result<AgentSessionView> {
        if !source.execute {
            return Err(Error::NotFound);
        }
        let log = self.history(id).await?;
        let permit = self.permit(id, &source).await?;
        Ok(AgentSessionView::new(id, permit, source, &log))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Turn {
    request_id: Uuid,
    revision: usize,
    prompt: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Resume {
    request_id: Uuid,
    revision: usize,
    choice: Option<u8>,
}

pub(super) async fn resume(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Json(input): Json<Resume>,
) -> Result<Response> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    let change = Change::Resume {
        request_id: input.request_id,
        choice: input.choice,
    };
    writer.submit(id, input.revision, change).await
}

pub(super) async fn turn(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Json(input): Json<Turn>,
) -> Result<Response> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    if !disclosure::text(&input.prompt) {
        return Ok(crate::api::write::rejected(Error::Invalid(
            "Remove credentials before sending a prompt",
        )));
    }
    if input.prompt.len() > 16384 || serde_json::to_vec(&input.prompt)?.len() > 30 * 1024 {
        return Ok(StatusCode::PAYLOAD_TOO_LARGE.into_response());
    }
    if input.prompt.trim().is_empty() || input.request_id.is_nil() {
        return Err(Error::Invalid("Invalid Ask turn"));
    }
    let change = Change::Continue {
        request_id: input.request_id,
        prompt: input.prompt,
    };
    writer.submit(id, input.revision, change).await
}

pub(super) async fn list(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
) -> Result<Json<Vec<AgentSessionView>>> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    let input = (writer.actor.clone(), writer.repo.ownership_epoch);
    let sessions = app::query_output(
        writer
            .cell
            .client
            .query::<queue::List>(writer.repo.id, None, input)
            .await,
    )?;
    // The Repository ledger bounds this projection to four private sessions.
    let mut views = Vec::new();
    for id in sessions {
        // Repository and AgentSession reads are separate snapshots. Expiry
        // or erasure in between must not hide the author's other sessions.
        let read = async {
            let source = writer.source(id).await?;
            writer.session_view(id, source).await
        };
        match read.await {
            Ok(view) => views.push(view),
            Err(Error::NotFound | Error::SessionRequired | Error::Cell(cells::Error::Expired)) => {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    writer.authorize(writer.login).await?;
    views.sort_unstable_by_key(|v| std::cmp::Reverse((v.updated_ms, v.session_id)));
    Ok(Json(views))
}

pub(super) async fn delete(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
) -> Result<StatusCode> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    // Losing either reply is safe. Only the original scope can erase a
    // delivered session, including on a retry after its slot disappeared.
    writer.control(id, queue::Control::Revoke).await?;
    let key = writer.key(id);
    let input = Erase {
        key,
        actor: writer.actor,
        epoch: writer.repo.ownership_epoch,
    };
    app::command_output(
        writer
            .cell
            .client
            .command::<Erase>(Address::AgentSession(key), app::mutation_identity()?, input)
            .await,
    )?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct Cursor {
    #[serde(default)]
    after: usize,
}

pub(super) async fn events(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id)): Path<(String, String, Uuid)>,
    Query(cursor): Query<Cursor>,
    headers: HeaderMap,
) -> Result<Response> {
    let writer = Writer::open(&server, &principal, owner.clone(), name.clone()).await?;
    writer.active(id).await?;
    let source = writer.source(id).await?;
    let mut log = writer.conversation(id, &source).await?;
    let mut after = cursor.after;
    if let Some(last) = headers.get("last-event-id") {
        after = after.max(
            last.to_str()
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or(Error::Invalid("Invalid event cursor"))?,
        );
    }
    if after > log.revision() {
        return Err(Error::Conflict);
    }
    let stream = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == "text/event-stream"));
    let Ok(admission) = super::super::read_admission::acquire_metadata(&server) else {
        return Ok(super::super::read_admission::busy());
    };
    let revision = log.revision();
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
    if !stream {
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
    }
    // Hold at most one verified page per admitted stream. Revalidate the
    // delegation before every event, including buffered ones.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let stream = futures_util::stream::unfold(
        (after, records, server, principal, owner, name, source),
        move |(after, mut records, server, principal, owner, name, source)| async move {
            loop {
                let next = async {
                    let writer = Writer::open(&server, &principal, owner.clone(), name.clone())
                        .await
                        .ok()?;
                    if records.len() == 0 {
                        let log = writer.conversation(id, &source).await.ok()?;
                        if after > log.revision()
                            || (after == log.revision()
                                && matches!(log.status(), "completed" | "interrupted" | "waiting"))
                        {
                            return None;
                        }
                        records = writer.records_after(id, &source, log, after).await.ok()?;
                    } else {
                        writer.permit(id, &source).await.ok()?;
                    }
                    Some(records.next())
                };
                let record = tokio::select! {
                    ()=server.cancellation.cancelled()=>return None,
                    result=tokio::time::timeout_at(deadline,next)=>result.ok()??,
                };
                if let Some(r) = record {
                    let seq = after + 1;
                    let msg = Event::default()
                        .id(seq.to_string())
                        .json_data(AgentEvent::project(seq, &r).ok()?)
                        .ok()?;
                    return Some((
                        Ok::<_, Infallible>(msg),
                        (seq, records, server, principal, owner, name, source),
                    ));
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        },
    );
    let response = Sse::new(stream)
        .keep_alive(Default::default())
        .into_response();
    Ok(super::super::read_admission::retain(response, admission))
}
