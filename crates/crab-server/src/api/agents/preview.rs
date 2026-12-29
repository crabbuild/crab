//! Frame IDs identify a single allocation. They never replace author authorization.
use super::*;
use axum::extract::Query;
use cells::agents::{Change, PreviewAction, PreviewFrame, ReadPreview};

impl Writer<'_> {
    async fn preview_source(&self, id: Uuid) -> Result<Source> {
        self.active(id).await?;
        let source = self.source(id).await?;
        let profile = self.permit(id, &source).await?.profile;
        if source.capture != Some(self.key(id))
            || !profile
                .execution
                .as_ref()
                .is_some_and(|e| e.browser_preview)
        {
            return Err(Error::NotFound);
        }
        Ok(source)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Control {
    revision: usize,
    action: PreviewAction,
}

pub(super) async fn control(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id, view)): Path<(String, String, Uuid, Uuid)>,
    Json(input): Json<Control>,
) -> Result<StatusCode> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    let source = writer.preview_source(id).await?;
    if let PreviewAction::Open {
        path,
        workspace_revision,
    } = &input.action
    {
        if !cells::agents::preview_path(path) {
            return Err(Error::Conflict);
        }
        let mut log = writer.history(id).await?;
        if log.revision() != input.revision || log.status() != "completed" || log.approval.is_some()
        {
            return Err(Error::Conflict);
        }
        writer.restore(id, &source, &mut log).await?;
        let saved = workspace::Workspace::load(&log)?;
        if *workspace_revision != saved.revision || saved.files.is_empty() {
            return Err(Error::Conflict);
        }
        // A deletion shadows the base. Only an untouched entry needs a
        // bounded lookup in the private pin, before reserving a view.
        let eligible = match saved.files.get(path) {
            Some(file) => file.text.is_some(),
            None => {
                let _slot = crate::api::read_admission::acquire_bulk(&server)
                    .map_err(|_| Error::CellUnavailable)?;
                let tool = tools::Tool::ReadWorkspace {
                    path: path.clone(),
                    start: None,
                    offset: None,
                };
                let entry = tools::read(&writer, &source, tool, Some(&log)).await?;
                entry["text"].is_string()
            }
        };
        writer.permit(id, &source).await?;
        if !eligible {
            return Err(Error::Conflict);
        }
    }
    writer
        .update(id, view, input.revision, Change::Preview(input.action))
        .await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
pub(super) struct Cursor {
    after: Option<u8>,
}

pub(super) async fn frame(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name, id, view)): Path<(String, String, Uuid, Uuid)>,
    Query(cursor): Query<Cursor>,
) -> Result<Response> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    let source = writer.preview_source(id).await?;
    let key = writer.key(id);
    let input = (
        key,
        writer.actor.clone(),
        writer.repo.ownership_epoch,
        view,
        cursor.after,
    );
    let frame: PreviewFrame = app::query_output(
        writer
            .cell
            .client
            .query::<ReadPreview>(Address::AgentSession(key), None, input)
            .await,
    )?
    .ok_or(Error::NotFound)?;
    writer.permit(id, &source).await?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(frame),
    )
        .into_response())
}
