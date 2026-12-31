use super::*;

#[test]
fn every_target_preserves_its_routing_identity() {
    let id = Uuid::from_u128(1);
    let other = Uuid::from_u128(2);
    let uuid = id.to_string();
    let attempt = format!("{id}:{other}:3");
    let session = format!("{id}:{other}");
    let shard = format!("{id}/4/0000000a");
    for (target, class, namespace, name, route) in [
        (
            Address::Repository(id),
            "Repository",
            "REPOSITORIES",
            uuid.as_str(),
            "/repositories/",
        ),
        (
            Address::ActionRun(actions::Key {
                repository: id,
                run: other,
                attempt: 3,
            }),
            "ActionRun",
            "ACTION_RUNS",
            &attempt,
            "/action-runs/",
        ),
        (
            Address::AgentSession(agents::Key {
                repository: id,
                session: other,
            }),
            "AgentSession",
            "AGENT_SESSIONS",
            &session,
            "/agent-sessions/",
        ),
        (
            Address::Directory,
            "Directory",
            "DIRECTORY",
            "directory",
            "/",
        ),
        (
            Address::Organization(id),
            "Organization",
            "ORGANIZATIONS",
            &uuid,
            "/organizations/",
        ),
        (Address::Tenant(id), "Tenant", "TENANTS", &uuid, "/tenants/"),
        (Address::Billing, "Billing", "BILLING", "billing", "/"),
        (
            Address::Catalog(catalog::Partition::Rows(1)),
            "CatalogPartition",
            "CATALOG_PARTITIONS",
            "rows-0001",
            "/catalog/",
        ),
        (
            Address::XetIndex(xet_index::Partition::for_key(id, &[0xab; 32])),
            "XetIndex",
            "XET_INDEXES",
            &shard,
            "/xet-index/",
        ),
        (
            Address::PackageRegistryCatalog,
            "PackageRegistryCatalog",
            "PACKAGE_REGISTRY_CATALOG",
            "package-registry-catalog",
            "/",
        ),
        (
            Address::PackageRegistry(id),
            "PackageRegistry",
            "PACKAGE_REGISTRIES",
            &uuid,
            "/package-registries/",
        ),
    ] {
        assert_eq!((target.class(), target.namespace()), (class, namespace));
        assert_eq!(target.name(), name);
        assert_eq!(target.path(), format!("{route}{name}"));
        assert_eq!(Address::parse(&target.path()).unwrap(), target);
        let bytes = serde_json::to_vec(&target).unwrap();
        assert_eq!(serde_json::from_slice::<Address>(&bytes).unwrap(), target);
    }
}

#[test]
fn partitions_and_attempts_reject_noncanonical_names() {
    let id = Uuid::from_u128(1);
    for path in [
        format!("/action-runs/{id}:{id}:01"),
        format!("/agent-sessions/{id}:{}", Uuid::nil()),
        "/catalog/rows-0017".into(),
        "/catalog/names-64".into(),
        format!("/xet-index/{id}/4/00000010"),
    ] {
        assert!(Address::parse(&path).is_err(), "{path}");
    }
}

#[test]
fn ordinary_requests_and_stored_replies_keep_their_wire_bytes() {
    const COMMAND: &[u8] = br#"{"target":{"kind":"repository","id":"00000000-0000-0000-0000-000000000001"},"operation":2989890803,"mutation":{"request_id":"00000000-0000-0000-0000-000000000002","issued_at_ms":1000,"expires_at_ms":2000},"input":true,"minimum":null}"#;
    const REPLY: &[u8] = br#"{"revision":7,"rejected":true,"output":4}"#;
    let command: Request = serde_json::from_slice(COMMAND).unwrap();
    assert_eq!(command.target, Address::Repository(Uuid::from_u128(1)));
    assert_eq!(command.operation, operation_id("repository.test.counter"));
    assert_eq!(command.mutation.unwrap().request_id, Uuid::from_u128(2));
    assert_eq!(serde_json::to_vec(&command).unwrap(), COMMAND);
    let reply: Reply = serde_json::from_slice(REPLY).unwrap();
    assert!(reply.rejected);
    assert_eq!(serde_json::to_vec(&reply).unwrap(), REPLY);
}

#[test]
fn envelopes_reject_unknown_fields() {
    let request = serde_json::json!({
        "target":{"kind":"directory"}, "operation":1, "input":null, "extra":1
    });
    assert!(serde_json::from_value::<Request>(request).is_err());
    let reply = serde_json::json!({"revision":1, "rejected":false, "output":0, "extra":1});
    assert!(serde_json::from_value::<Reply>(reply).is_err());
    let identity = serde_json::json!({"request_id":Uuid::from_u128(1), "issued_at_ms":1, "expires_at_ms":2, "extra":1});
    assert!(serde_json::from_value::<MutationIdentity>(identity).is_err());
}

#[test]
fn script_version_and_transport_limits_are_stable() {
    assert_eq!((SCRIPT, VERSION), ("crab-repository", "v1"));
    assert_eq!((MAX_REQUEST_BYTES, MAX_RESULT_BYTES), (4194304, 2097152));
}
