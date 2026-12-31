use super::*;
use cellule::bucket::Bucket;

fn manifest() -> Manifest {
    Manifest {
        cluster: Uuid::now_v7(),
        version_key: "/run/secrets/version-key".into(),
        voters: std::array::from_fn(|i| Voter {
            node: Uuid::now_v7(),
            disk: Uuid::now_v7(),
            process: Uuid::now_v7(),
            advertise: format!("https://voter{i}.example.com").parse().unwrap(),
            server_name: format!("voter{i}.example.com"),
            control: ([127, 0, 0, 1], 7000 + i as u16).into(),
            data: ([127, 0, 0, 1], 8000 + i as u16).into(),
            query: ([127, 0, 0, 1], 9000 + i as u16).into(),
        }),
    }
}

#[test]
fn every_cell_binding_has_a_distinct_raft_namespace_and_no_ordinary_factory() {
    let app = application::register(None, xet_index::INDEX_BYTES, true).unwrap();
    app.validate_deployment(&runtime::graph().primary).unwrap();
    let manifest = manifest();
    let mut identities = HashSet::new();
    for &(_, class) in runtime::CELL_BINDINGS {
        assert!(!app.supports_cell(class));
        let (initial, history) = manifest.namespace(app.as_ref(), class, true).unwrap();
        let (serving, retained) = manifest.namespace(app.as_ref(), class, false).unwrap();
        assert!(identities.insert(history.namespace.bytes()));
        assert_eq!(history, retained);
        assert_eq!(initial.initialize.unwrap().groups[0].voters.len(), 3);
        assert!(serving.initialize.is_none());
        assert_eq!(serving.namespace.minimum_durability, Durability::Quorum);
    }
}

#[test]
fn a_remote_voter_can_return_a_full_native_receipt() {
    let (host, _) = limits::profile();
    let transport = limits::transport();
    assert_eq!(host.execution.max_result_bytes, RESULT_BYTES);
    assert!(transport.max_query_response_bytes > host.execution.max_result_bytes);
    assert!(transport.max_query_request_bytes > host.max_input_bytes);
}

#[test]
fn only_catalog_and_organization_register_read_only_operations() {
    for &(_, class) in runtime::CELL_BINDINGS {
        let registered = definition(class).unwrap().contract(queries::READ).is_some();
        assert_eq!(
            registered,
            matches!(
                class,
                crate::cells::catalog::CLASS | crate::cells::organization::CLASS
            )
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quorum_and_ordinary_catalogs_cannot_share_a_root() {
    let domain = ExecutionDomain::new(tokio::runtime::Handle::current());
    let result = domain
        .run(async {
            let root = tempfile::tempdir().unwrap();
            let ordinary = Bucket::open_dev(&root.path().join("ordinary")).unwrap();
            let quorum = Bucket::open_dev(&root.path().join("quorum")).unwrap();
            let mut plan = manifest();
            check_ordinary(&ordinary).await.unwrap();
            assert!(plan.verify_root(&ordinary, true).await.is_err());
            plan.verify_root(&quorum, true).await.unwrap();
            assert!(check_ordinary(&quorum).await.is_err());
            plan.voters.swap(0, 1);
            assert!(plan.verify_root(&quorum, false).await.is_err());
        })
        .await;
    domain.shutdown().await;
    result.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_needs_retained_disk_and_fresh_process() {
    let domain = ExecutionDomain::new(tokio::runtime::Handle::current());
    let result = domain
        .run(async {
            let root = tempfile::tempdir().unwrap();
            let bucket = Bucket::open_dev(&root.path().join("voter")).unwrap();
            let mut plan = manifest();
            let voter = &mut plan.voters[0];
            assert!(matches!(
                voter.log_mode(&bucket, false).await.unwrap(),
                LogOpenMode::Create
            ));
            assert!(voter.log_mode(&bucket, true).await.is_err());
            voter.process = Uuid::now_v7();
            assert!(voter.log_mode(&bucket, false).await.is_err());
            assert!(matches!(
                voter.log_mode(&bucket, true).await.unwrap(),
                LogOpenMode::Resume
            ));
        })
        .await;
    domain.shutdown().await;
    result.unwrap();
}
