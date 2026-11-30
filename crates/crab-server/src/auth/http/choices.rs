use crate::AuthProvider;
use serde::Serialize;
use uuid::Uuid;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AuthChoice {
    pub id: Uuid,
    pub name: String,
    pub protocol: AuthProvider,
    pub can_sign_up: bool,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AuthChoices {
    pub items: Vec<AuthChoice>,
    pub next: Option<Uuid>,
}
