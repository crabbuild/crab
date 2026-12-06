use super::*;
use crate::cells::catalog::{
    Apply, Change, Get, Metadata, NameIntent, NameWork, Observation, Outcome, Partition, Query,
    RouteBinding, RouteName, Settlement, snapshot,
};

pub(super) async fn resolve(
    context: &Context,
    target: Address,
    bytes: &[u8],
) -> Result<Option<cellar::engine_api::HttpResponse>> {
    let request: Request = serde_json::from_slice(bytes)?;
    if request.operation != <Get as Read>::ID || request.mutation.is_some() {
        return Ok(None);
    }
    let Ok(Query::Resolve(name)) = serde_json::from_value(request.input) else {
        return Ok(None);
    };
    if request.target != target || Address::Catalog(name.partition()?) != target {
        return Err(Error::Invalid(
            "catalog name lookup belongs to another route partition",
        ));
    }
    let reply = fetch_cell(
        context,
        Request {
            target,
            operation: <Get as Read>::ID,
            mutation: None,
            input: serde_json::to_value(Query::Route(name))?,
            minimum: request.minimum,
        },
    )
    .await?;
    let Observation::Route(slot) = serde_json::from_value(reply.output)? else {
        return Err(Error::Invalid("catalog route returned metadata"));
    };
    // Only a binding committed by the metadata owner is visible, including
    // retained aliases. A reservation alone cannot admit a request.
    if let Some(binding) = slot.pending {
        let candidate = metadata(context, binding).await?;
        if candidate.is_some() {
            let response = resolved_response(context, reply.revision, candidate)?;
            return Ok(Some(response));
        }
    }
    let active = match slot.active {
        Some(binding) => metadata(context, binding).await?,
        None => None,
    };
    Ok(Some(resolved_response(context, reply.revision, active)?))
}

async fn metadata(context: &Context, binding: RouteBinding) -> Result<Option<Box<Metadata>>> {
    let reply = fetch_cell(
        context,
        Request {
            target: Address::Catalog(Partition::metadata(binding.repository)),
            operation: <Get as Read>::ID,
            mutation: None,
            input: serde_json::to_value(Query::BoundRepository(binding))?,
            minimum: None,
        },
    )
    .await?;
    match serde_json::from_value(reply.output)? {
        Observation::Repository(record) => Ok(record),
        _ => Err(Error::Invalid("catalog repository lookup returned a route")),
    }
}

fn resolved_response(
    context: &Context,
    revision: u64,
    record: Option<Box<Metadata>>,
) -> Result<cellar::engine_api::HttpResponse> {
    let body = serde_json::to_vec(&Reply {
        revision,
        rejected: false,
        output: serde_json::to_value(Observation::Resolved(record))?,
    })?;
    if body.len() > MAX_RESULT_BYTES {
        return Err(Error::Invalid("catalog name lookup exceeds its byte limit"));
    }
    cellar::sdk::http::Response::new(
        200,
        body,
        vec![("content-type".into(), "application/json".into())],
    )
    .into_http(context)
    .map_err(Error::sdk)
}

pub(super) async fn alarm(context: &Context) -> Result<()> {
    let storage = context.storage().map_err(Error::sdk)?;
    if context
        .identity()
        .and_then(|identity| identity.name.as_deref())
        == Some("manifest")
    {
        return sweep_snapshot(context, &storage).await;
    }
    let now_ms = super::super::unix_now_ms()?;
    let work = storage
        .transaction_sync(|storage| {
            Ok(catalog::next_name_work(&Transaction::alarm(
                storage, now_ms,
            ))?)
        })
        .map_err(Error::sdk)?;
    let result = match work {
        Some(NameWork::Reserve(intent)) => reserve(context, &storage, intent).await,
        Some(NameWork::Settle(settlement)) => settle(context, &storage, settlement).await,
        None => return Ok(()),
    };
    if let Err(error) = result {
        tracing::warn!(%error, "Catalog name recovery will be retried");
    }
    Ok(())
}

async fn sweep_snapshot(context: &Context, storage: &Storage) -> Result<()> {
    let now_ms = super::super::unix_now_ms()?;
    let work = storage
        .transaction_sync(|storage| Ok(snapshot::next_sweep(&Transaction::alarm(storage, now_ms))?))
        .map_err(Error::sdk)?;
    let Some(work) = work else {
        return Ok(());
    };
    let target = Address::Catalog(Partition::Snapshot(work.shard));
    let result = command_from_alarm::<snapshot::SweepPages>(context, target, work.clone()).await;
    let next = match result {
        Ok(next) => next,
        Err(Error::NotInitialized) => None,
        Err(error) => {
            tracing::warn!(%error, "Catalog snapshot cleanup will be retried");
            return Ok(());
        }
    };
    storage
        .transaction_sync(|storage| {
            snapshot::finish_sweep(&Transaction::alarm(storage, now_ms), work, next)?;
            Ok(())
        })
        .map_err(Error::sdk)
}

async fn reserve(context: &Context, storage: &Storage, intent: Box<NameIntent>) -> Result<()> {
    let name = RouteName::new(&intent.record.owner, &intent.record.name)?;
    let target = Address::Catalog(name.partition()?);
    initialize_from_alarm(context, target).await?;
    let outcome = command_from_alarm::<Apply>(
        context,
        target,
        Change::Reserve {
            name: name.clone(),
            repository: intent.record.id,
            operation: intent.operation,
            expected_generation: intent.expected_generation,
        },
    )
    .await?;
    let now_ms = super::super::unix_now_ms()?;
    storage
        .transaction_sync(|storage| {
            catalog::record_reservation(
                &Transaction::alarm(storage, now_ms),
                intent,
                name,
                outcome,
            )?;
            Ok(())
        })
        .map_err(Error::sdk)
}

async fn settle(context: &Context, storage: &Storage, settlement: Settlement) -> Result<()> {
    let target = Address::Catalog(settlement.name.partition()?);
    let outcome = command_from_alarm::<Apply>(
        context,
        target,
        Change::Settle {
            name: settlement.name.clone(),
            binding: settlement.binding,
            commit: true,
        },
    )
    .await?;
    if outcome != Outcome::Settled {
        return Err(Error::Invalid(
            "Committed catalog name conflicts with route reservation",
        ));
    }
    let now_ms = super::super::unix_now_ms()?;
    storage
        .transaction_sync(|storage| {
            catalog::acknowledge_settlement(&Transaction::alarm(storage, now_ms), &settlement)?;
            Ok(())
        })
        .map_err(Error::sdk)
}
