use super::*;
use crate::cells::repository::actions as queue;
use crate::cells::unix_now_ms;

pub(super) async fn repository(context: &Context) -> Result<()> {
    let storage = context.storage().map_err(Error::sdk)?;
    let now = unix_now_ms()?;
    let work = storage
        .transaction_sync(|s| Ok(queue::due(&Transaction::alarm(s, now))?))
        .map_err(Error::sdk)?;
    let Some((capture, retry)) = work else {
        return Ok(());
    };
    let key = capture.run.key;
    // Record the retry before crossing the native output gate. A lost reply
    // replays the identical capture at the same destination.
    let result =
        command_from_alarm::<actions::Start>(context, Address::ActionRun(key), capture).await;
    if !matches!(result, Ok(saved) if saved==key) {
        tracing::warn!(run=%key.run,"Actions start delivery pending");
        return Ok(());
    }
    storage
        .transaction_sync(|s| {
            Ok(queue::acknowledged(
                &Transaction::alarm(s, now),
                key,
                retry,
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
