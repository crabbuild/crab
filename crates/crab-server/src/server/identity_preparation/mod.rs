use super::{Server, identity_source};
use crate::{
    app,
    cells::{Address, directory::AccountsExist},
    git_import::identity_preparation::{
        Error,
        inventory::certificate::{self, Advance, Certificate},
    },
};
use tokio::sync::{Mutex, watch};

#[derive(Clone, Copy)]
pub(super) struct State {
    catalog: bool,
    imports: bool,
    accounts: bool,
}

impl State {
    pub(super) fn ready(&self) -> bool {
        self.catalog && self.imports && self.accounts
    }
}

pub(crate) struct Preparation {
    state: watch::Sender<State>,
    import_work: Mutex<()>,
}

impl Preparation {
    pub(super) fn new(catalog: bool, imports: bool, accounts: bool) -> Self {
        Self {
            state: watch::channel(State {
                catalog,
                imports,
                accounts,
            })
            .0,
            import_work: Mutex::new(()),
        }
    }

    pub(crate) fn ready(&self) -> bool {
        self.state.borrow().ready()
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<State> {
        self.state.subscribe()
    }

    pub(crate) fn set_catalog(&self, ready: bool) {
        self.state.send_if_modified(|state| {
            if state.catalog == ready {
                return false;
            }
            state.catalog = ready;
            true
        });
    }

    fn set_imports(&self, ready: bool) {
        self.state.send_if_modified(|state| {
            if state.imports == ready {
                return false;
            }
            state.imports = ready;
            true
        });
    }

    fn set_accounts(&self, ready: bool) {
        self.state.send_if_modified(|state| {
            if state.accounts == ready {
                return false;
            }
            state.accounts = ready;
            true
        });
    }

    pub(in crate::server) async fn prepare_accounts(
        &self,
        server: &Server,
        input: crate::auth::accounts::preparation::Prepare,
    ) -> Result<Vec<crate::auth::accounts::preparation::Receipt>, crate::auth::AuthError> {
        let _guard = self.import_work.lock().await;
        let auth = server
            .auth
            .as_ref()
            .ok_or(crate::auth::AuthError::Disabled)?;
        self.set_accounts(false);
        auth.close_accounts_preparation();
        let result = auth.prepare_accounts(server, input).await;
        self.set_accounts(auth.refresh_accounts_prepared().await);
        result
    }

    pub(in crate::server) async fn certify_accounts(
        &self,
        server: &Server,
        input: crate::auth::accounts::preparation::Certify,
    ) -> Result<crate::auth::accounts::preparation::Certificate, crate::auth::AuthError> {
        let _guard = self.import_work.lock().await;
        let auth = server
            .auth
            .as_ref()
            .ok_or(crate::auth::AuthError::Disabled)?;
        self.set_accounts(false);
        auth.close_accounts_preparation();
        let result = auth.certify_accounts(server, input).await;
        self.set_accounts(auth.refresh_accounts_prepared().await);
        result
    }

    pub(super) async fn refresh(&self, server: &Server) {
        // Probes and certificate writes share this lock. A pre-write storage
        // observation must not reopen the gate after certification closes it.
        let _guard = self.import_work.lock().await;
        self.refresh_locked(server).await;
    }

    async fn refresh_locked(&self, server: &Server) {
        let accounts = match server.auth.as_ref() {
            Some(auth) => auth.refresh_accounts_prepared().await,
            None => true,
        };
        self.set_accounts(accounts);
        let probe = async {
            let catalog = server
                .catalog()
                .ok_or(app::Error::NotFound)
                .map_err(Error::authority)?;
            let source = identity_source::configured(server, "crab import preparation source v1")
                .map_err(Error::authority)?;
            certificate::admitted(catalog.root(), source.fingerprint(), &server.cancellation).await
        };
        let ready = match probe.await {
            Ok(ready) => ready,
            Err(error) => {
                tracing::warn!(?error, "import identity preparation could not be verified");
                false
            }
        };
        self.set_imports(ready);
    }

    pub(in crate::server) async fn certify(
        &self,
        server: &Server,
        input: Advance,
    ) -> Result<Certificate, Error> {
        let _guard = self.import_work.lock().await;
        if input.actor.is_nil() || !crate::catalog::identity::valid_reason(&input.reason) {
            return Err(Error::Invalid(
                "Certification needs a registered operator and reason",
            ));
        }
        let cells = server
            .cells()
            .ok_or(app::Error::CellUnavailable)
            .map_err(Error::authority)?;
        // Private transport grants authority. Current registration verifies
        // operator attribution after waiting, including on checkpoint replay.
        let present = app::query_output(
            cells
                .query::<AccountsExist>(Address::Directory, None, vec![input.actor])
                .await,
        )
        .map_err(Error::authority)?;
        match present.as_slice() {
            [true] => {}
            [false] => return Err(Error::authority(app::Error::NotFound)),
            _ => {
                return Err(Error::authority(app::Error::CellContract(
                    "Import certification account count is invalid",
                )));
            }
        }
        let catalog = server
            .catalog()
            .ok_or(app::Error::NotFound)
            .map_err(Error::authority)?;
        let source = identity_source::configured(server, "crab import preparation source v1")
            .map_err(Error::authority)?;
        self.set_imports(false);
        let result = certificate::advance(
            catalog.root(),
            source.fingerprint(),
            input,
            &server.cancellation,
        )
        .await;
        // Durable status governs admission after success, conflict or an
        // uncertain reply. Cancellation leaves the closed gate for refresh.
        self.refresh_locked(server).await;
        result
    }
}

#[cfg(test)]
mod tests;
