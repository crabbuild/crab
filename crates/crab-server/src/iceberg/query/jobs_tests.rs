use super::*;
use crate::{
    auth::Identity,
    cells::repository::iceberg_history::{Completion, Submission},
    tests::http::Harness,
};
use axum::http::StatusCode;
use serde_json::Value;

#[tokio::test(flavor = "multi_thread")]
async fn background_cancellation_fences_publication_and_keeps_a_completed_result() {
    let h = Harness::with_ci_key("iceberg-job-control").await;
    let alice = h.login().await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let actor = Identity {
        issuer: h.server.auth.as_ref().unwrap().issuer().to_owned(),
        subject: "alice-id".into(),
        name: "Alice".into(),
    };
    let owner = history::owner(&repo, &actor).unwrap();
    let history = "/api/repos/team/private/tables/queries";
    let delete = async |url: &str| h.write(Method::DELETE, url, &alice, Value::Null).await;
    for (account, cancel_first) in [
        ("another-owner", true),
        (owner.as_str(), true),
        (owner.as_str(), false),
    ] {
        let attempt = Attempt {
            request: Uuid::now_v7(),
            lease: Uuid::now_v7(),
        };
        let token = CancellationToken::new();
        let _active = h.server.iceberg.jobs.track(attempt.lease, &token);
        let begin = || Action::Begin {
            digest: "digest".into(),
            commit: Some("pin".into()),
            submission: Submission {
                comparison: None,
                owner: account.into(),
                background: true,
                statement: None,
                restart: None,
                statement_hash: "hash".into(),
            },
        };
        let submit = |action| change(&h.server, &repo, attempt, action);
        submit(begin()).await.unwrap();
        let url = format!("{history}/{}", attempt.lease);
        let status = h
            .http
            .get(format!("{}{url}", h.origin))
            .header("cookie", &alice)
            .send()
            .await
            .unwrap();
        if account != owner {
            assert_eq!(status.status(), StatusCode::NOT_FOUND);
            assert_eq!(delete(&url).await.status(), StatusCode::NOT_FOUND);
            assert!(!token.is_cancelled());
            submit(Action::Renew).await.unwrap();
            continue;
        }
        assert_eq!(status.headers()["cache-control"], "no-store");
        assert_eq!(status.headers()["retry-after"], "2");
        assert_eq!(status.json::<Value>().await.unwrap()["state"], "running");
        let finish = || Action::Finish {
            defer: false,
            done: Completion {
                object: None,
                state: RunState::Completed,
                inputs: Some("[]".into()),
                result_bytes: 1,
                ipc: Some("YQ==".into()),
            },
        };
        let successor = Attempt {
            lease: Uuid::now_v7(),
            ..attempt
        };
        let replacement = CancellationToken::new();
        let _recovered = h.server.iceberg.jobs.track(successor.lease, &replacement);
        if cancel_first {
            submit(Action::Start(Job {
                paged: false,
                background: true,
                actor: actor.clone(),
                ownership: repo.ownership_epoch,
                placement: repo.identity.placement_generation(),
                request: "{}".into(),
                commit: "pin".into(),
                partitions: 2,
                exchange: None,
                pages: vec![],
                fingerprint: "0".repeat(64),
            }))
            .await
            .unwrap();
            submit(Action::Defer).await.unwrap();
            assert!(matches!(
                change(&h.server, &repo, successor, Action::Resume)
                    .await
                    .unwrap(),
                Outcome::RecoverBackground(_)
            ));
        } else {
            submit(finish()).await.unwrap();
        }
        let first = delete(&url)
            .await
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(
            first["state"],
            if cancel_first {
                "cancelled"
            } else {
                "completed"
            }
        );
        assert!(!token.is_cancelled());
        assert_eq!(replacement.is_cancelled(), cancel_first);
        assert!(change(&h.server, &repo, successor, finish()).await.is_err());
        assert!(submit(finish()).await.is_err());
        assert_eq!(
            submit(begin()).await.unwrap(),
            Outcome::Existing(attempt.lease)
        );
        assert_eq!(delete(&url).await.json::<Value>().await.unwrap(), first);
        assert_eq!(h.json(&url, &alice).await, first);
        let response = h
            .http
            .get(format!("{}{history}?result={}", h.origin, attempt.lease))
            .header("cookie", &alice)
            .send()
            .await
            .unwrap();
        if cancel_first {
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        } else {
            assert_eq!(response.bytes().await.unwrap().as_ref(), b"a");
        }
    }
    h.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_uploads_lose_staged_blocks_without_a_new_submission() {
    use crate::cells::repository::iceberg_history::Age;
    let h = Harness::with_ci_key("iceberg-abandoned-blocks").await;
    let repo = h
        .server
        .repositories
        .get(&("team".into(), "private".into()))
        .unwrap();
    let cell = app::repository_cell(&h.server, &repo).unwrap();
    let attempt = Attempt {
        request: Uuid::now_v7(),
        lease: Uuid::now_v7(),
    };
    let submit = |action| change(&h.server, &repo, attempt, action);
    submit(Action::Begin {
        digest: "digest".into(),
        commit: Some("original".into()),
        submission: Submission {
            comparison: None,
            owner: "actor".into(),
            background: true,
            statement: None,
            restart: None,
            statement_hash: "hash".into(),
        },
    })
    .await
    .unwrap();
    submit(Action::StageResult {
        start: 0,
        blocks: vec!["YQ==".into()],
    })
    .await
    .unwrap();
    submit(Action::Release).await.unwrap();
    let age = |days| {
        cell.client.command::<Age>(
            &cell.target,
            app::mutation_identity().unwrap(),
            (attempt.lease, days),
        )
    };
    assert_eq!(age(1).await.unwrap().output, (true, true));
    tokio::time::timeout(Duration::from_secs(20), async {
        while age(0).await.unwrap().output.0 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    let receipt =
        super::super::read::<Status>(&h.server, &repo, ("actor".to_owned(), attempt.lease))
            .await
            .unwrap()
            .unwrap();
    assert!(receipt.state == RunState::Interrupted);
    h.close().await;
}
