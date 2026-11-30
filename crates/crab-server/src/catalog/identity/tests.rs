use super::*;
use serde_json::json;

const ISSUER: &str = "https://source.test";
const SOURCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ALICE: Uuid = Uuid::from_bytes([1; 16]);
const BOB: Uuid = Uuid::from_bytes([2; 16]);
const OPERATOR: Uuid = Uuid::from_bytes([3; 16]);
const REPOSITORY: Uuid = Uuid::from_bytes([4; 16]);

fn identity(subject: &str) -> Value {
    json!({"issuer":ISSUER,"subject":subject})
}

// Frozen schema-3 input. Do not serialize current serving types to manufacture
// legacy fixtures: that would stop testing the retained wire contract.
fn record() -> Value {
    json!({
        "id":REPOSITORY,"owner":"team","name":"project","prefix":"team/project",
        "placement_generation":1,"application":"cell_ready","description":"Retained project",
        "members":[{"subject":"alice","name":"Alice","access":"admin"}],
        "groups":[{"group":"Engineering","access":"read"}],"protected_branches":[]
    })
}

fn document() -> Value {
    json!({"schema_version":3,"version":7,"repositories":[record()]})
}

fn mappings() -> BTreeMap<(String, String), Uuid> {
    BTreeMap::from([((ISSUER.into(), "alice".into()), ALICE)])
}

async fn stored(value: Value) -> CatalogStore {
    let store = crab_storage::Store::new(Arc::new(object_store::memory::InMemory::new()));
    let catalog = CatalogStore::new(StorageRoot::memory(store, "repositories"));
    catalog
        .root
        .store
        .create_strict_with_etag(
            &catalog.path,
            Bytes::from(serde_json::to_vec(&value).unwrap()),
        )
        .await
        .unwrap();
    catalog
}

async fn legacy(catalog: &CatalogStore) -> Legacy {
    match catalog
        .identity_source(SOURCE, Some(ISSUER), &[])
        .await
        .unwrap()
    {
        Snapshot::Legacy(raw) => *raw,
        Snapshot::Prepared(_) => panic!("fixture unexpectedly prepared"),
    }
}

#[tokio::test]
async fn inventory_includes_live_deleted_transfer_and_archived_authorities_but_not_retirement_attribution()
 {
    let mut value = document();
    value["repositories"][0]["personal_owner"] = identity("owner");
    value["repositories"][0]["fork_owner"] = identity("fork-owner");
    value["repositories"][0]["fork_creator"] = identity("fork-creator");
    value["repositories"][0]["transfer"] = json!({
        "requester":identity("requester"),"recipient":{"kind":"account","identity":identity("recipient")}
    });
    value["deleted_repositories"] = json!([
        {"repository":record(),"actor":identity("deleter")},
        {"repository":record(),"actor":identity("system-retirement"),"retired_for_removal":true}
    ]);
    value["former_repository_grants"] = json!({ Uuid::from_bytes([8;16]).to_string(): {
        BOB.to_string(): {"grants":{REPOSITORY.to_string():{"member":{"subject":"archived","name":"Archived","access":"read"}}}}
    }});
    let catalog = stored(value).await;
    let raw = legacy(&catalog).await;
    let entries = raw.requirements();
    let subjects: std::collections::BTreeSet<_> = entries
        .iter()
        .map(|entry| entry.identity.subject.as_str())
        .collect();
    assert_eq!(
        subjects,
        [
            "alice",
            "owner",
            "fork-owner",
            "fork-creator",
            "requester",
            "recipient",
            "deleter",
            "archived"
        ]
        .into()
    );
    assert_eq!(
        entries
            .iter()
            .find(|entry| entry.identity.subject == "archived")
            .unwrap()
            .expected_account,
        Some(BOB)
    );
}

#[tokio::test]
async fn conversion_commits_account_authority_without_changing_addresses_ids_or_historical_actor_bytes()
 {
    let mut value = document();
    value["repositories"][0]["personal_owner"] = identity("alice");
    value["repositories"][0]["transfer"] = json!({
        "id":Uuid::from_bytes([5;16]),"requester":identity("alice"),
        "recipient":{"kind":"account","identity":identity("bob")},
        "recipient_label":"@bob","from_owner":"team","from_name":"project","name":"project",
        "version":0,"expires_at_ms":5000,"state":"pending"
    });
    let catalog = stored(value.clone()).await;
    let audit_path = catalog
        .root
        .path(".crab/http-server/v1/audit/membership/retained-object");
    let audit_bytes = Bytes::from_static(b"retained historical audit bytes");
    catalog
        .root
        .store
        .create_strict_with_etag(&audit_path, audit_bytes.clone())
        .await
        .unwrap();
    assert!(matches!(
        catalog.load_snapshot().await,
        Err(CatalogError::AccountPreparationRequired)
    ));
    let raw = legacy(&catalog).await;
    let mut accounts = mappings();
    accounts.insert((ISSUER.into(), "bob".into()), BOB);
    let prepared = raw
        .convert(
            catalog.root(),
            &accounts,
            OPERATOR,
            "Reviewed original deployment".into(),
        )
        .unwrap();
    let converted = serde_json::to_value(&prepared).unwrap();
    for field in [
        "id",
        "owner",
        "name",
        "prefix",
        "description",
        "application",
        "groups",
        "protected_branches",
    ] {
        assert_eq!(
            converted["repositories"][0][field], value["repositories"][0][field],
            "{field}"
        );
    }
    assert_eq!(
        converted["repositories"][0]["members"][0],
        json!({"account":ALICE,"name":"Alice","access":"admin"})
    );
    assert_eq!(
        converted["repositories"][0]["personal_owner"]["identity"],
        identity("alice")
    );
    assert_eq!(
        converted["repositories"][0]["transfer"]["recipient"],
        json!({"kind":"account","authority":{"kind":"account","account":BOB}})
    );
    let receipt = prepared.identity_preparation.clone().unwrap();
    catalog
        .commit_identity_preparation(raw, &prepared)
        .await
        .unwrap();
    let reopened = CatalogStore::new(catalog.root.clone());
    let (saved, _) = reopened.load().await.unwrap();
    assert_eq!(saved.identity_preparation, Some(receipt));
    assert_eq!(saved.version, 8);
    assert_eq!(
        catalog
            .root
            .store
            .get_with_etag_bounded(&audit_path, 1024)
            .await
            .unwrap()
            .0,
        audit_bytes
    );
}

#[tokio::test]
async fn unsupported_application_states_are_refused_before_account_conversion_inventory() {
    for application in [json!("CellReady"), json!("unknown"), json!(null)] {
        let mut value = document();
        value["repositories"][0]["application"] = application;
        let catalog = stored(value).await;
        let before = catalog
            .root
            .store
            .get_with_etag_bounded(&catalog.path, 8 * 1024 * 1024)
            .await
            .unwrap();
        assert!(
            catalog
                .identity_source(SOURCE, Some(ISSUER), &[])
                .await
                .is_err()
        );
        assert_eq!(
            catalog
                .root
                .store
                .get_with_etag_bounded(&catalog.path, 8 * 1024 * 1024)
                .await
                .unwrap(),
            before
        );
    }
}

#[tokio::test]
async fn preparation_conflicts_after_any_source_write_even_at_the_same_catalog_revision() {
    let catalog = stored(document()).await;
    let first = legacy(&catalog).await;
    let second = legacy(&catalog).await;
    let prepared = first
        .convert(catalog.root(), &mappings(), OPERATOR, "Reviewed".into())
        .unwrap();
    catalog
        .commit_identity_preparation(first, &prepared)
        .await
        .unwrap();
    assert!(matches!(
        catalog.commit_identity_preparation(second, &prepared).await,
        Err(CatalogError::Conflict)
    ));
    assert_eq!(catalog.load().await.unwrap().0.version, 8);
}

#[tokio::test]
async fn missing_foreign_and_extra_mappings_never_write_the_catalog() {
    let catalog = stored(document()).await;
    let before = catalog
        .root
        .store
        .get_with_etag_bounded(&catalog.path, MAX_CATALOG_BYTES)
        .await
        .unwrap();
    let raw = legacy(&catalog).await;
    assert!(
        raw.convert(
            catalog.root(),
            &BTreeMap::new(),
            OPERATOR,
            "Reviewed".into()
        )
        .is_err()
    );
    let mut extra = mappings();
    extra.insert((ISSUER.into(), "unrequested".into()), BOB);
    assert!(
        raw.convert(catalog.root(), &extra, OPERATOR, "Reviewed".into())
            .is_err()
    );
    let mut foreign = document();
    foreign["repositories"][0]["personal_owner"] =
        json!({"issuer":"https://other.test","subject":"alice"});
    let foreign_catalog = stored(foreign).await;
    let raw = legacy(&foreign_catalog).await;
    let mut accounts = mappings();
    accounts.insert(("https://other.test".into(), "alice".into()), BOB);
    assert!(
        raw.convert(
            foreign_catalog.root(),
            &accounts,
            OPERATOR,
            "Reviewed".into()
        )
        .is_err()
    );
    assert_eq!(
        catalog
            .root
            .store
            .get_with_etag_bounded(&catalog.path, MAX_CATALOG_BYTES)
            .await
            .unwrap(),
        before
    );
}

#[tokio::test]
async fn archived_account_mismatch_and_conflicting_origins_require_operator_repair() {
    let mut value = document();
    let organization = Uuid::from_bytes([6; 16]);
    value["former_repository_grants"] = json!({organization.to_string(): {
        BOB.to_string(): {"removed_version":2,"prune_after":1000,"grants":{
            REPOSITORY.to_string():{"ownership_epoch":0,"member":{"subject":"alice","name":"Alice","access":"read"}}
        }}
    }});
    let catalog = stored(value.clone()).await;
    let raw = legacy(&catalog).await;
    assert!(
        raw.convert(catalog.root(), &mappings(), OPERATOR, "Reviewed".into())
            .is_err()
    );
    value["former_repository_grants"][organization.to_string()][ALICE.to_string()] =
        value["former_repository_grants"][organization.to_string()][BOB.to_string()].clone();
    let catalog = stored(value).await;
    assert!(legacy(&catalog).await.requirements()[0].conflicting_accounts);
}

#[tokio::test]
async fn preparation_pages_pin_the_complete_raw_document_and_original_client() {
    let mut value = document();
    value["repositories"][0]["members"] = (0..51).map(|i| json!({"subject":format!("user-{i:02}"),"name":format!("User {i}"),"access":"read"})).collect();
    let catalog = stored(value).await;
    let raw = legacy(&catalog).await;
    let first = raw.page(None, None).unwrap();
    assert_eq!(first.items.len(), 50);
    assert_eq!(
        raw.page(Some(&first.catalog_digest), first.next.as_ref())
            .unwrap()
            .items
            .len(),
        1
    );
    assert!(raw.page(None, first.next.as_ref()).is_err());
    let changed = match catalog
        .identity_source(&"b".repeat(64), Some(ISSUER), &[])
        .await
        .unwrap()
    {
        Snapshot::Legacy(raw) => *raw,
        _ => panic!(),
    };
    assert!(matches!(
        changed.page(Some(&first.catalog_digest), first.next.as_ref()),
        Err(CatalogError::Conflict)
    ));
}

#[tokio::test]
async fn derived_personal_addresses_are_verified_once_and_preserved() {
    let mut value = document();
    let address = legacy_namespace(&IdentityKey {
        issuer: ISSUER.into(),
        subject: "alice".into(),
    });
    value["repositories"][0]["owner"] = address.clone().into();
    let catalog = stored(value).await;
    let raw = legacy(&catalog).await;
    let prepared = raw
        .convert(catalog.root(), &mappings(), OPERATOR, "Reviewed".into())
        .unwrap();
    assert_eq!(prepared.repositories[0].owner, address);
    assert_eq!(
        prepared.repositories[0].personal_namespace(),
        Some(AccountAuthority::Account { account: ALICE })
    );
    let mut unknown = document();
    unknown["repositories"][0]["owner"] = format!("user-{}", "0".repeat(32)).into();
    assert!(
        stored(unknown)
            .await
            .identity_source(SOURCE, Some(ISSUER), &[])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn local_owner_has_explicit_authority_and_does_not_enroll_a_directory_account() {
    let mut value = document();
    value["repositories"][0]["owner"] = LOCAL_NAMESPACE.into();
    value["repositories"][0]["members"] = json!([]);
    value["repositories"][0]["groups"] = json!([]);
    let catalog = stored(value).await;
    let raw = match catalog.identity_source(SOURCE, None, &[]).await.unwrap() {
        Snapshot::Legacy(raw) => *raw,
        _ => panic!(),
    };
    assert!(raw.requirements().is_empty());
    let prepared = raw
        .convert(
            catalog.root(),
            &BTreeMap::new(),
            OPERATOR,
            "Reviewed local trust".into(),
        )
        .unwrap();
    assert_eq!(
        prepared.repositories[0].personal_namespace(),
        Some(AccountAuthority::Local)
    );
}

#[tokio::test]
async fn pending_membership_work_unknown_fields_and_mixed_formats_refuse_preparation() {
    for (field, data) in [
        ("pending_membership_audit", json!({"retained":"event"})),
        ("pending_membership_changes", json!({"retained":"decision"})),
        ("identity_preparation", json!(null)),
    ] {
        let mut value = document();
        value[field] = data;
        assert!(
            stored(value)
                .await
                .identity_source(SOURCE, Some(ISSUER), &[])
                .await
                .is_err(),
            "{field}"
        );
    }
    let mut value = document();
    value["repositories"][0]["members"][0]["account"] = json!(ALICE);
    assert!(
        stored(value)
            .await
            .identity_source(SOURCE, Some(ISSUER), &[])
            .await
            .is_err()
    );
    let mut value = document();
    value["repositories"][0]["unknown_authority"] = json!(true);
    let catalog = stored(value).await;
    assert!(
        legacy(&catalog)
            .await
            .convert(catalog.root(), &mappings(), OPERATOR, "Reviewed".into())
            .is_err()
    );
}

#[tokio::test]
async fn preparation_cannot_rehabilitate_a_subject_that_the_tagged_grant_reader_rejected() {
    for subject in [" alice", "alice ", "", &"a".repeat(513)] {
        let mut value = document();
        value["repositories"][0]["members"][0]["subject"] = subject.into();
        let catalog = stored(value).await;
        assert!(matches!(
            catalog.identity_source(SOURCE, Some(ISSUER), &[]).await,
            Err(CatalogError::Invalid("catalog member subject is invalid"))
        ));
    }
}

#[tokio::test]
async fn explicit_personal_owner_recovery_preserves_the_namespace_without_recreating_a_member_grant()
 {
    let mut value = document();
    let original = IdentityKey {
        issuer: ISSUER.into(),
        subject: "alice".into(),
    };
    let address = legacy_namespace(&original);
    // Independent b3sum golden for the original branch's v1 namespace recipe.
    assert_eq!(address, "user-9f9b7836b5d1e012d5d6220b49d57aeb");
    value["repositories"][0]["owner"] = address.clone().into();
    value["repositories"][0]["members"] = json!([{"subject":"bob","name":"Bob","access":"read"}]);
    let catalog = stored(value).await;
    assert!(
        catalog
            .identity_source(SOURCE, Some(ISSUER), &[])
            .await
            .is_err()
    );
    let claims = vec![owners::Claim {
        repository: REPOSITORY,
        identity: original,
    }];
    let raw = match catalog
        .identity_source(SOURCE, Some(ISSUER), &claims)
        .await
        .unwrap()
    {
        Snapshot::Legacy(raw) => *raw,
        _ => panic!("fixture unexpectedly prepared"),
    };
    let mut accounts = mappings();
    accounts.insert((ISSUER.into(), "bob".into()), BOB);
    let document = raw
        .convert(
            catalog.root(),
            &accounts,
            OPERATOR,
            "Recover original namespace owner".into(),
        )
        .unwrap();
    let record = &document.repositories[0];
    assert_eq!(record.owner, address);
    assert_eq!(
        record.personal_namespace(),
        Some(AccountAuthority::Account { account: ALICE })
    );
    assert_eq!(
        record
            .members
            .iter()
            .map(|member| (member.account, member.access))
            .collect::<Vec<_>>(),
        vec![(BOB, RepositoryAccess::Read)]
    );
    assert_eq!(
        document
            .identity_preparation
            .as_ref()
            .unwrap()
            .owner_claims_digest,
        owners::digest(&claims).unwrap()
    );
    catalog
        .commit_identity_preparation(raw, &document)
        .await
        .unwrap();
    assert_eq!(catalog.load().await.unwrap().0, document);
}

#[tokio::test]
async fn owner_recovery_rejects_wrong_identity_issuer_repository_duplicates_and_bound_owners() {
    let original = IdentityKey {
        issuer: ISSUER.into(),
        subject: "alice".into(),
    };
    let mut value = document();
    value["repositories"][0]["owner"] = legacy_namespace(&original).into();
    let good = owners::Claim {
        repository: REPOSITORY,
        identity: original,
    };
    let mut wrong_identity = good.clone();
    wrong_identity.identity.subject = "bob".into();
    let mut wrong_issuer = good.clone();
    wrong_issuer.identity.issuer = "https://other.test".into();
    let mut wrong_repository = good.clone();
    wrong_repository.repository = BOB;
    let catalog = stored(value.clone()).await;
    let before = catalog
        .root
        .store
        .get_with_etag_bounded(&catalog.path, MAX_CATALOG_BYTES)
        .await
        .unwrap();
    for claims in [
        vec![wrong_identity],
        vec![wrong_issuer],
        vec![wrong_repository],
        vec![good.clone(), good.clone()],
    ] {
        assert!(
            catalog
                .identity_source(SOURCE, Some(ISSUER), &claims)
                .await
                .is_err()
        );
    }
    assert_eq!(
        catalog
            .root
            .store
            .get_with_etag_bounded(&catalog.path, MAX_CATALOG_BYTES)
            .await
            .unwrap(),
        before
    );
    value["repositories"][0]["personal_owner"] = identity("alice");
    assert!(
        stored(value)
            .await
            .identity_source(SOURCE, Some(ISSUER), &[good])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn owner_claims_are_canonical_and_bound_to_the_reviewed_catalog_digest() {
    let alice = IdentityKey {
        issuer: ISSUER.into(),
        subject: "alice".into(),
    };
    let mut value = document();
    value["repositories"][0]["owner"] = legacy_namespace(&alice).into();
    let catalog = stored(value).await;
    let automatic = legacy(&catalog).await;
    let claims = [owners::Claim {
        repository: REPOSITORY,
        identity: alice,
    }];
    let explicit = match catalog
        .identity_source(SOURCE, Some(ISSUER), &claims)
        .await
        .unwrap()
    {
        Snapshot::Legacy(raw) => *raw,
        _ => panic!("fixture unexpectedly prepared"),
    };
    assert_ne!(automatic.digest, explicit.digest);
    assert!(matches!(
        explicit.page(Some(&automatic.digest), None),
        Err(CatalogError::Conflict)
    ));
    let second = owners::Claim {
        repository: BOB,
        identity: IdentityKey {
            issuer: ISSUER.into(),
            subject: "bob".into(),
        },
    };
    assert_eq!(
        owners::digest(&[claims[0].clone(), second.clone()]).unwrap(),
        owners::digest(&[second, claims[0].clone()]).unwrap()
    );
}
