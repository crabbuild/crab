use super::*;
use crate::cells::repository::agents as queue;

pub(super) async fn repository(context: &Context, host: Option<&RepositoryHost>) -> Result<()> {
    let storage = context.storage().map_err(Error::sdk)?;
    let now = crate::cells::unix_now_ms()?;
    if let Some(host) = host
        && let Some(pin) = storage
            .transaction_sync(|s| Ok(queue::retire(&Transaction::alarm(s, now))?))
            .map_err(Error::sdk)?
    {
        storage.sync().await.map_err(Error::sdk)?;
        let work = crate::cells::repository::actions::push::Work::RetireAgent(pin);
        if host.source_work.try_send(work).is_err() {
            tracing::warn!("Agent root retirement deferred");
        }
    }
    let work = storage
        .transaction_sync(|s| Ok(queue::due(&Transaction::alarm(s, now))?))
        .map_err(Error::sdk)?;
    let Some((turn, retry)) = work else {
        return Ok(());
    };
    // The retry must survive a lost start reply. Never hold the sender's
    // transaction while crossing the Cell boundary.
    storage.sync().await.map_err(Error::sdk)?;
    let key = turn.key;
    let result =
        command_from_alarm::<agents::Start>(context, Address::AgentSession(key), turn).await;
    if !matches!(result, Ok(saved) if saved == key) {
        tracing::warn!(session=%key.session, "AgentSession start delivery pending");
        return Ok(());
    }
    let now = crate::cells::unix_now_ms()?;
    storage
        .transaction_sync(|s| Ok(queue::acknowledge(&Transaction::alarm(s, now), key, retry)?))
        .map_err(Error::sdk)
}
