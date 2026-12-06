use super::*;
use crate::cells::{organization::dataset_admission, repository::dataset_jobs::FenceTicket};

pub(super) async fn alarm(context: &Context) -> Result<()> {
    let storage = context.storage().map_err(Error::sdk)?;
    let now_ms = crate::cells::unix_now_ms()?;
    let ticket = storage
        .transaction_sync(|storage| {
            Ok(dataset_admission::due(&Transaction::alarm(
                storage, now_ms,
            ))?)
        })
        .map_err(Error::sdk)?;
    let Some(ticket) = ticket else {
        return Ok(());
    };
    let result = async {
        command_from_alarm::<FenceTicket>(
            context,
            Address::Repository(ticket.target.scope.repository),
            ticket.clone(),
        )
        .await?;
        let now_ms = crate::cells::unix_now_ms()?;
        storage
            .transaction_sync(|storage| {
                dataset_admission::Release::execute(
                    &mut Transaction::alarm(storage, now_ms),
                    ticket.clone(),
                )?;
                Ok(())
            })
            .map_err(Error::sdk)
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(organization = %ticket.organization, generation = ticket.generation, %error, "Dataset reservation recovery will be retried");
    }
    Ok(())
}
