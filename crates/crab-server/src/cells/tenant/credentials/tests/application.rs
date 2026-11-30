use super::{
    super::*,
    fixture::{DAY, Fixture, read_at},
};
use crate::cells::{
    Address,
    directory::connections::{
        Owner,
        oidc_applications::{Application, GetOwner},
    },
};

#[tokio::test]
async fn approved_native_references_name_the_exact_distinct_registered_application() {
    let f = Fixture::new().await;
    let other = f.add_tenant().await;
    assert_ne!(f.sso.application, other.sso.application);
    let capture = f.capture(PersonalCredential::PersonalToken { id: Uuid::now_v7() });
    let candidate = f
        .candidate(
            capture.clone(),
            RepositoryAccess::Write,
            Fixture::now() + 7 * DAY,
        )
        .await;
    let application = Application::from_client(&candidate.runtime.evidence.client)
        .unwrap()
        .unwrap()
        .key()
        .unwrap();
    assert_eq!(candidate.sso.application, application);
    let mut malformed = candidate.clone();
    malformed.sso.application = other.sso.application;
    assert!(malformed.validate_shape().is_err());
    f.authorize(candidate).await;
    let selected = f.selected(capture).await.unwrap();
    assert_eq!(selected.application, application);
    let owner = read_at::<GetOwner>(&f.client, Address::Directory, selected.application)
        .await
        .unwrap();
    assert_eq!(owner.connection, f.connection);
    assert_eq!(owner.owner, Owner::Tenant { tenant: f.tenant });
    assert_ne!(owner.connection, other.connection);
    f.close().await;
}
