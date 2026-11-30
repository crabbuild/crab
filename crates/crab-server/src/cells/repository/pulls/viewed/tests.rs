use super::*;
use crate::{
    app::mutation_identity,
    cells::{
        RepositoryCell,
        repository::{CreatePull, CreatePullInput, CreatePullOutcome},
    },
    tests::server as fixtures,
};
use uuid::Uuid;

fn actor() -> RepositoryActor {
    RepositoryActor {
        authority: crate::auth::ActorAuthority::Account {
            account: Uuid::now_v7(),
        },
        attribution: crate::cells::repository::RepositoryAuthor {
            issuer: "https://first.example".into(),
            subject: "same-subject".into(),
            name: "Reviewer".into(),
        },
    }
}
async fn set(
    cell: &RepositoryCell,
    actor: &RepositoryActor,
    version: u64,
    file: &str,
    viewed: bool,
) -> SetViewedOutcome {
    cell.client
        .command::<SetViewedFile>(
            &cell.target,
            mutation_identity().unwrap(),
            SetViewedInput {
                target: ViewedKey {
                    pull: 1,
                    actor: actor.clone(),
                },
                version,
                file: file.into(),
                viewed,
            },
        )
        .await
        .unwrap()
        .output
}
async fn read(cell: &RepositoryCell, actor: &RepositoryActor) -> ViewedFiles {
    let value = cell
        .client
        .query::<GetViewedFiles>(
            &cell.target,
            None,
            ViewedQuery {
                target: ViewedKey {
                    pull: 1,
                    actor: actor.clone(),
                },
                cursor: None,
            },
        )
        .await
        .unwrap()
        .output;
    let GetViewedOutcome::Page(page) = value else {
        panic!("Existing pull must expose private progress")
    };
    page
}
#[tokio::test(flavor = "multi_thread")]
async fn viewed_progress_uses_account_authority_across_aliases_and_keeps_spilled_files_private() {
    let server = fixtures::fixture().await;
    let cell = server
        .cells()
        .unwrap()
        .repository(server.repositories.values()[0].id)
        .unwrap();
    let original = actor();
    let created = cell
        .client
        .command::<CreatePull>(
            &cell.target,
            mutation_identity().unwrap(),
            CreatePullInput {
                code_owner_requests: Default::default(),
                metadata: Default::default(),
                draft: false,
                submission_id: *Uuid::now_v7().as_bytes(),
                author: original.clone(),
                title: "Review".into(),
                body: String::new(),
                base_ref: "refs/heads/main".into(),
                head_ref: "refs/heads/feature".into(),
                head_repository: None,
                base_oid: "a".repeat(40),
                head_oid: "b".repeat(40),
            },
        )
        .await
        .unwrap()
        .output;
    assert!(matches!(created, CreatePullOutcome::Created(_)));
    let marks = INLINE_FILES + 2;
    for index in 0..marks {
        let file = format!("{index:064x}{}", "a".repeat(64));
        let result = set(&cell, &original, index as u64, &file, true).await;
        assert!(matches!(result,SetViewedOutcome::Saved(value) if value.version == index as u64+1));
    }
    let mut alias = original.clone();
    alias.attribution.issuer = "https://second.example".into();
    alias.attribution.subject = "new-subject".into();
    let saved = read(&cell, &alias).await;
    assert_eq!(
        (saved.version, saved.files.len(), saved.next),
        (marks as u64, marks, None)
    );
    let unrelated = actor();
    let empty = read(&cell, &unrelated).await;
    assert_eq!((empty.version, empty.files.len()), (0, 0));
    let spill = format!("{:064x}{}", marks - 1, "a".repeat(64));
    assert!(matches!(
        set(&cell, &alias, 0, &spill, false).await,
        SetViewedOutcome::Conflict
    ));
    assert!(
        matches!(set(&cell,&alias,marks as u64,&spill,false).await,SetViewedOutcome::Saved(value) if value.version == marks as u64+1)
    );
    assert_eq!(read(&cell, &original).await.files.len(), marks - 1);
    assert_eq!(read(&cell, &unrelated).await.files.len(), 0);
    fixtures::close(&server).await;
}
