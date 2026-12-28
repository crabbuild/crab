use super::views::AgentSessionView;
use super::*;
use crate::cells::agents::{Change, Erase, History, Journal, Update};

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
        let next = app::command_output(
            self.cell
                .client
                .command::<Update>(Address::AgentSession(key), app::mutation_identity()?, input)
                .await,
        )?
        .ok_or(Error::Conflict)?;
        // A lease renewal uses revision zero and writes no journal event.
        if revision != 0 && next > revision {
            self.server.agent_events.notify(key);
        }
        Ok(next)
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
    if let Some(response) = reject_prompt(input.request_id, &input.prompt)? {
        return Ok(response);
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
