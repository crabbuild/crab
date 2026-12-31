use super::*;

pub(super) async fn alarm(context: &Context) -> Result<()> {
    let storage = context.storage().map_err(Error::sdk)?;
    use catalog::Partition;
    use catalog::transaction::{self, Decide, DecideInput, Outcome, ReadDecision, Resolution};
    let now_ms = super::super::unix_now_ms()?;
    let commit = storage
        .transaction_sync(|storage| {
            Ok(transaction::alarm_work(&mut Transaction::alarm(
                storage, now_ms,
            ))?)
        })
        .map_err(Error::sdk)?;
    let Some(commit) = commit else {
        return Ok(());
    };
    let target = Address::Catalog(Partition::decision(commit.id));
    let reply = fetch_cell(
        context,
        Request {
            target,
            operation: ReadDecision::ID,
            mutation: None,
            input: serde_json::to_value(commit)?,
            minimum: None,
        },
    )
    .await?;
    let outcome = serde_json::from_value::<Option<Outcome>>(reply.output)?
        .ok_or(Error::Invalid("catalog preparation has no decision"))?;
    let outcome = if outcome == Outcome::Pending && now_ms >= commit.expires_at_ms {
        command_from_alarm::<Decide>(context, target, DecideInput::Expire(commit)).await?
    } else {
        outcome
    };
    if outcome != Outcome::Pending {
        storage
            .transaction_sync(|storage| {
                Ok(transaction::settle(
                    &Transaction::alarm(storage, now_ms),
                    Resolution { commit, outcome },
                )?)
            })
            .map_err(Error::sdk)?;
    }
    Ok(())
}
