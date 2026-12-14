use super::*;
use crate::cells::repository::actions as queue;
use crate::cells::unix_now_ms;

pub(super) async fn repository(context: &Context) -> Result<()> {
    let storage = context.storage().map_err(Error::sdk)?;
    let now = unix_now_ms()?;
    let work = storage
        .transaction_sync(|s| Ok(queue::due(&Transaction::alarm(s, now))?))
        .map_err(Error::sdk)?;
    let Some((delivery, retry)) = work else {
        return Ok(());
    };
    // The retry is durable before crossing the native output gate.
    let (key, delivered, result) = match delivery {
        queue::Delivery::Grant(grant) => {
            let key = grant.run.key;
            let jobs = grant.jobs.clone();
            let result =
                command_from_alarm::<actions::Grant>(context, Address::ActionRun(key), grant).await;
            if !matches!(result, Ok(saved) if saved == key) {
                tracing::warn!(run=%key.run,"Actions permit delivery pending");
                return Ok(());
            }
            let now = unix_now_ms()?;
            return storage
                .transaction_sync(|s| {
                    Ok(queue::granted(
                        &Transaction::alarm(s, now),
                        key,
                        &jobs,
                        retry,
                    )?)
                })
                .map_err(Error::sdk);
        }
        queue::Delivery::Start(capture) => {
            let key = capture.run.key;
            (
                key,
                None,
                command_from_alarm::<actions::Start>(context, Address::ActionRun(key), capture)
                    .await,
            )
        }
        queue::Delivery::Cancel(cancel) => {
            let key = cancel.run.key;
            (
                key,
                Some(cancel.scope.clone()),
                command_from_alarm::<actions::Cancel>(context, Address::ActionRun(key), cancel)
                    .await,
            )
        }
    };
    let Some(demand) = result.ok().filter(|saved| saved.key == key) else {
        tracing::warn!(run=%key.run,start=delivered.is_none(),"Actions delivery pending");
        return Ok(());
    };
    let now = unix_now_ms()?;
    storage
        .transaction_sync(|s| {
            Ok(queue::acknowledged(
                &mut Transaction::alarm(s, now),
                demand,
                retry,
                delivered,
            )?)
        })
        .map_err(Error::sdk)
}

pub(super) async fn run(context: &Context) -> Result<()> {
    let storage = context.storage().map_err(Error::sdk)?;
    let now = unix_now_ms()?;
    let work = storage
        .transaction_sync(|s| Ok(actions::due(&Transaction::alarm(s, now))?))
        .map_err(Error::sdk)?;
    let Some(run) = work else { return Ok(()) };
    let key = run.key;
    let result =
        command_from_alarm::<queue::Finish>(context, Address::Repository(key.repository), run)
            .await;
    if !matches!(result,Ok(saved) if saved==key) {
        tracing::warn!(run=%key.run,"Actions result delivery pending");
        return Ok(());
    }
    storage
        .transaction_sync(|s| Ok(actions::delivered(&Transaction::alarm(s, now))?))
        .map_err(Error::sdk)
}
