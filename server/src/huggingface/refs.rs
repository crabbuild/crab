//! Hub representations of native Git references and history.

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use crab_remote_git::{Commit, OperationKind, PageRequest};
use gix_hash::ObjectId;
use gix_object::{Kind, TagRef, WriteTo as _};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Caller, Hub, HubError, convert, hub};
use crate::{
    api::{
        datasets::{self, Problem},
        decode_cursor, encode_cursor, read_admission,
    },
    app,
    auth::Principal,
    git::{objects::commit_identity, receive},
};

#[derive(Deserialize)]
pub(super) struct RefsQuery {
    include_prs: Option<u8>,
}

pub(super) async fn list(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name)): Path<(String, String, String)>,
    Query(query): Query<RefsQuery>,
) -> Result<Json<Value>, HubError> {
    let permit =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let (repository, _) = hub.admit(&principal, &kind, &owner, &name).await?;
    let pinned = hub.pin(&repository, OperationKind::Repository).await?;
    let mut branches = Vec::new();
    let mut tags = Vec::new();
    let mut converts = Vec::new();
    let mut pull_requests = Vec::new();
    let include_prs = query.include_prs == Some(1);
    let default_branch = format!("refs/heads/{}", repository.config.default_branch);
    let has_head = pinned.git.refs().find(&default_branch).is_some();
    for reference in &pinned.git.refs().entries {
        // Dataset reads resolve this name to the virtual conversion, so a
        // pushed ref of the same name would list a commit nobody serves.
        if convert::is_revision(&kind, &reference.name) {
            continue;
        }
        let (prefix, group) = if reference.name.starts_with("refs/heads/") {
            ("refs/heads/", &mut branches)
        } else if reference.name.starts_with("refs/tags/") {
            ("refs/tags/", &mut tags)
        } else if reference.name.starts_with("refs/convert/") {
            ("refs/convert/", &mut converts)
        } else if include_prs && reference.name.starts_with("refs/pr/") {
            ("refs/pr/", &mut pull_requests)
        } else {
            continue;
        };
        group.push(json!({
            "name": &reference.name[prefix.len()..],
            "ref": reference.name,
            "targetCommit": reference.peeled.unwrap_or(reference.target).to_string(),
        }));
    }
    pinned
        .operation
        .finish(Ok(()))
        .await
        .map_err(HubError::read)?;
    // The dataset read takes its own metadata slot.
    drop(permit);
    if kind == "datasets"
        && has_head
        && let Some(head) = conversion_head(&hub, &principal, &owner, &name).await?
    {
        converts.push(json!({
            "name": "parquet",
            "ref": "refs/convert/parquet",
            "targetCommit": head.to_string(),
        }));
    }
    let mut response = json!({"branches": branches, "tags": tags, "converts": converts});
    if include_prs {
        response["pullRequests"] = json!(pull_requests);
    }
    Ok(Json(response))
}

/// The default branch head when at least one of its Splits has a Parquet
/// conversion. Reads job records and ready receipts only, and queues nothing.
/// A dataset without a resolvable layout has no conversion to list.
async fn conversion_head(
    hub: &Hub,
    principal: &Principal,
    owner: &str,
    name: &str,
) -> Result<Option<ObjectId>, HubError> {
    let hub_error = |problem: Problem| match problem {
        Problem::Access(app::Error::NotFound) => HubError::repository_not_found(),
        problem => HubError::from_response(&problem.into_response()),
    };
    let snapshot = match datasets::hub::open(&hub.server, principal, owner, name, None).await {
        Ok(snapshot) => snapshot,
        Err(problem) if datasets::missing_manifest(&problem) => return Ok(None),
        Err(Problem::Manifest(_) | Problem::Layout(_) | Problem::Card(_)) => return Ok(None),
        Err(problem) => return Err(hub_error(problem)),
    };
    let converted = snapshot
        .has_conversion(&hub.server)
        .await
        .map_err(hub_error)?;
    Ok(converted.then(|| snapshot.commit()))
}

#[derive(Deserialize)]
pub(super) struct HistoryQuery {
    cursor: Option<String>,
    #[serde(rename = "expand[]")]
    expand: Option<String>,
}

pub(super) async fn commits(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, revision)): Path<(String, String, String, String)>,
    Query(query): Query<HistoryQuery>,
    headers: HeaderMap,
) -> Result<Response, HubError> {
    let _permit =
        read_admission::acquire_metadata(&hub.server).map_err(|_| HubError::unavailable())?;
    let (repository, _) = hub.admit(&principal, &kind, &owner, &name).await?;
    let after = query
        .cursor
        .as_deref()
        .map(|cursor| decode_cursor(&hub.server.cursor_key, repository.id, cursor))
        .transpose()
        .map_err(|_| HubError::bad_request("The commit history cursor is invalid"))?;
    let request = PageRequest::new(100, after).map_err(HubError::read)?;
    let revision = super::pulls::revision(&hub, &repository, &revision).await?;
    let pinned = hub.pin(&repository, OperationKind::History).await?;
    let revision = pinned.hub_revision(&repository, revision);
    let read = async {
        let snapshot = pinned.git.snapshot(&revision, &pinned.operation).await?;
        let page = snapshot
            .history_by_commit_time(&request, &pinned.operation)
            .await?;
        Ok((snapshot.commit_oid(), page))
    }
    .await;
    let (commit, page) = pinned
        .operation
        .finish(read)
        .await
        .map_err(HubError::read)?;
    let formatted = query.expand.as_deref() == Some("formatted");
    let items = page
        .items
        .iter()
        .map(|commit| commit_json(commit, formatted))
        .collect::<Vec<_>>();
    let mut response = Json(items).into_response();
    if let Some(next) = page.next {
        // Pin the next URL to the starting commit even if the branch advances.
        let mut url = url::Url::parse(&format!(
            "{}/api/{kind}/{}/{}/commits/{commit}",
            hub.base(&headers),
            urlencoding::encode(&owner),
            urlencoding::encode(&name),
        ))
        .map_err(|_| HubError::internal("The next page's address is invalid"))?;
        url.query_pairs_mut().append_pair(
            "cursor",
            &encode_cursor(&hub.server.cursor_key, repository.id, next),
        );
        if formatted {
            url.query_pairs_mut().append_pair("expand[]", "formatted");
        }
        let next = HeaderValue::from_str(&format!("<{url}>; rel=\"next\""))
            .map_err(|_| HubError::internal("The next page's address is invalid"))?;
        response.headers_mut().insert(header::LINK, next);
    }
    Ok(response)
}

fn commit_json(commit: &Commit, formatted: bool) -> Value {
    let raw = String::from_utf8_lossy(&commit.message);
    let (title, message) = raw.split_once('\n').unwrap_or((&raw, ""));
    let title = title.trim_end_matches('\r');
    let message = message.trim_matches(&['\r', '\n'][..]);
    let mut item = json!({
        "id": commit.oid.to_string(),
        "authors": [{"user": String::from_utf8_lossy(&commit.author.name)}],
        "date": hub::timestamp(commit.committer.seconds.clamp(-62_135_596_800, 253_402_300_799)),
        "title": title, "message": message,
    });
    if formatted {
        let escape = |text: &str| {
            text.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        item["formatted"] = json!({"title": escape(title), "message": escape(message)});
    }
    item
}

#[derive(Deserialize)]
pub(super) struct NewTag {
    tag: String,
    message: Option<String>,
}

fn tag_ref(name: &str) -> Result<String, HubError> {
    let invalid = || HubError::bad_request("Enter a valid tag name");
    if name.is_empty()
        || name.len() > 255
        || name.trim() != name
        || name.starts_with("refs/")
        || name.starts_with('-')
    {
        return Err(invalid());
    }
    let reference = format!("refs/tags/{name}");
    crab_git::validate_push_refname(&reference).map_err(|_| invalid())?;
    Ok(reference)
}

pub(super) async fn create_tag(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, revision)): Path<(String, String, String, String)>,
    Json(input): Json<NewTag>,
) -> Result<Json<Value>, HubError> {
    let (repository, writer) = hub.writer(&principal, &kind, &owner, &name).await?;
    let reference = tag_ref(&input.tag)?;
    let pinned = hub.pin(&repository, OperationKind::Resolve).await?;
    let revision = super::pulls::revision(&hub, &repository, &revision).await?;
    let revision = pinned.hub_revision(&repository, revision);
    let exists = pinned.git.refs().find(&reference).is_some();
    let resolved = if exists {
        Ok(None)
    } else {
        pinned
            .git
            .resolve(&revision, &pinned.operation)
            .await
            .map(Some)
    };
    let resolved = pinned
        .operation
        .finish(resolved)
        .await
        .map_err(HubError::read)?;
    let Some(resolved) = resolved else {
        return Err(HubError::new(
            StatusCode::CONFLICT,
            "The tag already exists",
        ));
    };
    let key = (owner, name);
    if let Some(message) = input.message {
        let actor = crate::app::actor(&writer)
            .map_err(|error| HubError::from_response(&error.into_response()))?;
        let (name, email) = commit_identity(&actor);
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| HubError::internal("The clock is before 1970"))?
            .as_secs();
        let tagger = format!("{name} <{email}> {seconds} +0000");
        let target = resolved.commit.to_string();
        let mut object = Vec::new();
        TagRef {
            target: target.as_bytes().into(),
            target_kind: Kind::Commit,
            name: input.tag.as_bytes().into(),
            tagger: Some(tagger.as_bytes().into()),
            message: format!("{message}\n").as_bytes().into(),
            pgp_signature: None,
        }
        .write_to(&mut object)
        .map_err(|_| HubError::bad_request("The annotated tag is invalid"))?;
        let oid = crab_remote::objects::object_id(Kind::Tag, &object)
            .map_err(|_| HubError::internal("The annotated tag could not be hashed"))?;
        receive::publish_objects(
            Arc::clone(&hub.server),
            writer,
            key,
            crab_git::receive_plan::RefUpdate {
                name: reference,
                old: None,
                new: Some(oid),
            },
            vec![(Kind::Tag, object)],
            None,
            None,
        )
        .await
        .map_err(HubError::publication)?;
    } else {
        receive::create_tag(
            None,
            Arc::clone(&hub.server),
            writer,
            key,
            reference,
            resolved.commit,
        )
        .await
        .map_err(HubError::publication)?;
    }
    Ok(Json(json!({})))
}

pub(super) async fn delete_tag(
    State(hub): State<Hub>,
    Caller(principal): Caller,
    Path((kind, owner, name, tag)): Path<(String, String, String, String)>,
) -> Result<StatusCode, HubError> {
    let (repository, writer) = hub.writer(&principal, &kind, &owner, &name).await?;
    let reference = tag_ref(&tag)?;
    let pinned = hub.pin(&repository, OperationKind::Resolve).await?;
    let target = pinned.git.refs().find(&reference).map(|tag| tag.target);
    pinned
        .operation
        .finish(Ok(()))
        .await
        .map_err(HubError::read)?;
    let target = target.ok_or_else(HubError::revision_not_found)?;
    receive::delete_reference(
        Arc::clone(&hub.server),
        writer,
        (owner, name),
        reference,
        target,
    )
    .await
    .map_err(HubError::publication)?;
    Ok(StatusCode::NO_CONTENT)
}
