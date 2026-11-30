use super::*;

#[test]
fn maximum_check_results_fit_their_registered_output_bounds() {
    let target_prefix = "https://example.test/";
    let run = CheckRunRecord {
        number: 1,
        create_submission_id: [1; 16],
        author: RepositoryActor {
            authority: crate::auth::ActorAuthority::Local,
            attribution: RepositoryAuthor {
                issuer: "🦀".repeat(512),
                subject: "🦀".repeat(512),
                name: "🦀".repeat(160),
            },
        },
        oid: "0123456789abcdef0123456789abcdef01234567".into(),
        name: "🦀".repeat(100),
        status: 1,
        conclusion: None,
        details_url: Some(format!(
            "{target_prefix}{}",
            "a".repeat(2_048 - target_prefix.len())
        )),
        output_title: "🦀".repeat(200),
        version: 1,
        started_at_ms: Some(1),
        completed_at_ms: None,
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let page = CheckRunPage {
        runs: vec![run.clone(); 100],
        next: None,
    };
    assert!(serde_json::to_vec(&page).unwrap().len() <= 1024 * 1024);

    let mut escaped = run.clone();
    // Exercise the worst JSON escaping at the stored target URL limit.
    escaped.details_url = Some("\\".repeat(2_048));
    let status = CommitStatusRecord {
        number: 1,
        submission_id: [1; 16],
        author: escaped.author.clone(),
        oid: escaped.oid.clone(),
        context: escaped.name.clone(),
        state: 3,
        description: Some("🦀".repeat(140)),
        target_url: escaped.details_url.clone(),
        created_at_ms: 1,
    };
    let reports = |include_evidence| required::Reports {
        statuses: (0..MAX_STATUS_CONTEXTS)
            .map(|_| required::Status::from_record(status.clone(), include_evidence))
            .collect(),
        runs: (0..MAX_CHECK_RUNS_PER_COMMIT)
            .map(|_| required::Run::from_record(escaped.clone(), include_evidence))
            .collect(),
        connections: (0..16)
            .map(|_| integrations::RequiredConnection {
                id: uuid::Uuid::nil(),
                name: escaped.name.clone(),
                run: Some(required::Run::from_record(
                    escaped.clone(),
                    include_evidence,
                )),
            })
            .collect(),
    };
    let snapshot = required::Snapshot {
        head: reports(false),
        candidate: Some(reports(true)),
    };
    assert!(
        serde_json::to_vec(&snapshot).unwrap().len()
            < crate::cells::application::MAX_RESULT_BYTES - 256
    );

    let detail = CheckRunDetail {
        run,
        scan: None,
        scan_comparison: None,
        output: CheckOutputRecord {
            title: "🦀".repeat(200),
            summary: "s".repeat(32 * 1024),
            text: Some("t".repeat(64 * 1024)),
            steps: (0..10)
                .map(|index| CheckStepRecord {
                    name: format!("step-{index}"),
                    status: 1,
                    conclusion: None,
                    log: Some("l".repeat(8 * 1024)),
                })
                .collect(),
            annotations: vec![],
        },
    };
    assert!(serde_json::to_vec(&detail).unwrap().len() <= 256 * 1024);
}

#[test]
fn check_output_reopens_the_existing_record_format() {
    let fixture = "0000000174000000016d000000000000000000";
    let bytes = (0..fixture.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&fixture[index..index + 2], 16).unwrap())
        .collect::<Vec<_>>();
    let mut decoder = RecordDecoder::new(&bytes, 256 * 1024).unwrap();
    let output = CheckOutputRecord::decode(&mut decoder).unwrap();
    decoder.finish().unwrap();
    let expected = CheckOutputRecord {
        title: "t".into(),
        summary: "m".into(),
        text: None,
        steps: vec![],
        annotations: vec![],
    };
    assert_eq!(output, expected);
    let mut encoder = RecordEncoder::new(256 * 1024).unwrap();
    output.encode(&mut encoder).unwrap();
    assert_eq!(encoder.finish(), bytes);
}

fn check_actor(authority: crate::auth::ActorAuthority, subject: &str) -> RepositoryActor {
    RepositoryActor {
        authority,
        attribution: RepositoryAuthor {
            issuer: "https://identity.test".into(),
            subject: subject.into(),
            name: subject.into(),
        },
    }
}

fn check_input(actor: RepositoryActor, oid: &str) -> CreateCheckRunInput {
    CreateCheckRunInput {
        submission_id: *uuid::Uuid::now_v7().as_bytes(),
        author: actor,
        oid: oid.into(),
        name: "CI".into(),
        report: CheckReportInput {
            status: 1,
            conclusion: None,
            details_url: None,
            output: CheckOutputRecord {
                title: "CI".into(),
                summary: "Visible result".into(),
                text: None,
                steps: vec![],
                annotations: vec![],
            },
        },
        scan: None,
    }
}

async fn check_write<M: Mutation>(
    runtime: &crate::cells::runtime::TestRuntime,
    target: crate::cells::Address,
    input: M::Input,
) -> M::Output {
    runtime
        .client
        .command::<M>(target, crate::app::mutation_identity().unwrap(), input)
        .await
        .unwrap()
        .output
}

fn created(outcome: CreateCheckRunOutcome) -> CheckRunDetail {
    let CreateCheckRunOutcome::Created(detail) = outcome else {
        panic!("Expected a created check");
    };
    *detail
}

#[tokio::test(flavor = "multi_thread")]
async fn check_edits_and_receipts_follow_account_authority_and_preserve_attribution() {
    use crate::{
        auth::ActorAuthority,
        cells::{Address, runtime::TestRuntime},
    };
    let runtime = TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(uuid::Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let authority = ActorAuthority::Account {
        account: uuid::Uuid::now_v7(),
    };
    let original = check_actor(authority, "original-login");
    let alias = check_actor(authority, "another-approved-login");
    let other = check_actor(
        ActorAuthority::Account {
            account: uuid::Uuid::now_v7(),
        },
        "original-login",
    );
    let input = check_input(original.clone(), &"a".repeat(40));
    let first = created(check_write::<CreateCheckRun>(&runtime, target, input.clone()).await);
    let mut retry = input.clone();
    retry.author = alias.clone();
    assert_eq!(
        created(check_write::<CreateCheckRun>(&runtime, target, retry).await),
        first
    );
    let mut collision = input;
    collision.author = other.clone();
    assert_eq!(
        check_write::<CreateCheckRun>(&runtime, target, collision).await,
        CreateCheckRunOutcome::RequestConflict
    );
    let mut edit = UpdateCheckRunInput {
        submission_id: *uuid::Uuid::now_v7().as_bytes(),
        actor: alias,
        oid: first.run.oid.clone(),
        number: first.run.number,
        version: first.run.version,
        report: CheckReportInput {
            status: 2,
            conclusion: Some(5),
            details_url: None,
            output: CheckOutputRecord {
                title: "Passed".into(),
                ..first.output.clone()
            },
        },
    };
    let updated = check_write::<UpdateCheckRun>(&runtime, target, edit.clone()).await;
    let UpdateCheckRunOutcome::Updated(saved) = &updated else {
        panic!("Expected visible alias edit");
    };
    assert_eq!(saved.run.author, original);
    assert_eq!(saved.run.output_title, "Passed");
    edit.actor = check_actor(authority, "third-approved-login");
    assert_eq!(
        check_write::<UpdateCheckRun>(&runtime, target, edit.clone()).await,
        updated
    );
    edit.actor = other.clone();
    assert_eq!(
        check_write::<UpdateCheckRun>(&runtime, target, edit.clone()).await,
        UpdateCheckRunOutcome::RequestConflict
    );
    edit.submission_id = *uuid::Uuid::now_v7().as_bytes();
    edit.version = saved.run.version;
    assert_eq!(
        check_write::<UpdateCheckRun>(&runtime, target, edit).await,
        UpdateCheckRunOutcome::Forbidden
    );
    let visible = runtime
        .client
        .query::<GetCheckRun>(
            target,
            None,
            CheckRunKey {
                oid: first.run.oid,
                number: first.run.number,
                baseline: None,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(visible, **saved);
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn check_machine_owners_are_typed_and_integration_scope_is_repository_bound() {
    use crate::{
        auth::ActorAuthority,
        cells::{Address, runtime::TestRuntime},
    };
    let runtime = TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let repository = uuid::Uuid::now_v7();
    let target = Address::Repository(repository);
    runtime.client.initialize(target).await.unwrap();
    let identity = uuid::Uuid::now_v7();
    let organization = uuid::Uuid::now_v7();
    let automation = check_actor(
        ActorAuthority::Automation {
            organization,
            identity,
        },
        "same-provenance",
    );
    let input = check_input(automation, &"a".repeat(40));
    let first = created(check_write::<CreateCheckRun>(&runtime, target, input.clone()).await);
    let foreign = [
        ActorAuthority::Local,
        ActorAuthority::Account { account: identity },
        ActorAuthority::Automation {
            organization: uuid::Uuid::now_v7(),
            identity,
        },
        ActorAuthority::Integration {
            repository,
            integration: identity,
        },
    ];
    for authority in foreign {
        let edit = UpdateCheckRunInput {
            submission_id: *uuid::Uuid::now_v7().as_bytes(),
            actor: check_actor(authority, "same-provenance"),
            oid: first.run.oid.clone(),
            number: first.run.number,
            version: 1,
            report: input.report.clone(),
        };
        assert_eq!(
            check_write::<UpdateCheckRun>(&runtime, target, edit).await,
            UpdateCheckRunOutcome::Forbidden
        );
    }
    let integration = ActorAuthority::Integration {
        repository,
        integration: identity,
    };
    let mut forged = check_actor(
        ActorAuthority::Account {
            account: uuid::Uuid::now_v7(),
        },
        &identity.to_string(),
    );
    forged.attribution.issuer = "urn:crab:integration:github-actions".into();
    assert_eq!(integrations::github_connection(forged.authority), None);
    assert_eq!(integrations::github_connection(integration), Some(identity));
    let wrong = check_input(
        check_actor(
            ActorAuthority::Integration {
                repository: uuid::Uuid::now_v7(),
                integration: identity,
            },
            "same-provenance",
        ),
        &"a".repeat(40),
    );
    assert!(
        runtime
            .client
            .command::<CreateCheckRun>(target, crate::app::mutation_identity().unwrap(), wrong)
            .await
            .is_err()
    );
    let reports = runtime
        .client
        .query::<ListCheckRuns>(
            target,
            None,
            ListCheckRunsInput {
                oid: first.run.oid.clone(),
                before: None,
                limit: 100,
                scans_only: false,
            },
        )
        .await
        .unwrap()
        .output;
    assert_eq!(reports.runs, vec![first.run]);
    runtime.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn scan_baselines_follow_account_authority_across_login_provenance() {
    use crate::{
        auth::ActorAuthority,
        cells::{Address, runtime::TestRuntime},
    };
    let runtime = TestRuntime::start("127.0.0.1:8788".parse().unwrap()).await;
    let target = Address::Repository(uuid::Uuid::now_v7());
    runtime.client.initialize(target).await.unwrap();
    let account = ActorAuthority::Account {
        account: uuid::Uuid::now_v7(),
    };
    let base = "a".repeat(40);
    let head = "b".repeat(40);
    let scan_input = |actor, oid: &str| {
        let mut input = check_input(actor, oid);
        input.name = "Code scanning / audit".into();
        input.report.status = 2;
        input.report.conclusion = Some(5);
        input.scan = Some(scans::Scan {
            tools: [1; 32],
            complete: true,
            findings: vec![],
        });
        input
    };
    check_write::<CreateCheckRun>(
        &runtime,
        target,
        scan_input(check_actor(account, "original-login"), &base),
    )
    .await;
    let alias = created(
        check_write::<CreateCheckRun>(
            &runtime,
            target,
            scan_input(check_actor(account, "another-approved-login"), &head),
        )
        .await,
    );
    let other = created(
        check_write::<CreateCheckRun>(
            &runtime,
            target,
            scan_input(
                check_actor(
                    ActorAuthority::Account {
                        account: uuid::Uuid::now_v7(),
                    },
                    "original-login",
                ),
                &head,
            ),
        )
        .await,
    );
    let detail = |number| CheckRunKey {
        oid: head.clone(),
        number,
        baseline: Some(base.clone()),
    };
    let compared = runtime
        .client
        .query::<GetCheckRun>(target, None, detail(alias.run.number))
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(
        compared.scan_comparison,
        Some(scans::Comparison::Ready {
            introduced: 0,
            existing: 0,
            unclassified: 0,
            annotations: vec![]
        })
    );
    let compared = runtime
        .client
        .query::<GetCheckRun>(target, None, detail(other.run.number))
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(compared.scan_comparison, Some(scans::Comparison::Missing));
    runtime.shutdown().await.unwrap();
}
