use crate::{
    app,
    auth::{AuthError, Authentication, Session},
    cells::{
        Address,
        directory::notifications::email::{self, BindEmail, Binding},
    },
    server::Server,
};

pub(super) async fn bind_email(
    server: &Server,
    auth: &Authentication,
    session: &Session,
    address: Option<String>,
) -> Result<(), AuthError> {
    let consent = auth.notification_consent(session).await?;
    let cells = server.cells().ok_or(crate::cells::Error::Unavailable)?;
    let mutation =
        app::mutation_identity().map_err(|source| AuthError::Authority(Box::new(source)))?;
    cells
        .command::<BindEmail>(
            Address::Directory,
            mutation,
            Binding {
                account: session.account,
                consent,
                address: address.filter(|address| email::valid_address(address)),
            },
        )
        .await?;
    Ok(())
}
