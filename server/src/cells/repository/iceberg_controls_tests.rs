use super::*;

fn save(revision: Uuid) -> Update {
    Update::Save {
        revision,
        actor: Identity {
            issuer: "test".into(),
            subject: "owner".into(),
            name: "Admin".into(),
        },
        policy: IcebergPolicy {
            owner: "Data".into(),
            classification: "internal".into(),
            share_results: false,
            admin_sql_only: true,
            rule: Some(IcebergRule {
                reference: "refs/heads/dev".into(),
                namespace: "analytics".into(),
                table: "events".into(),
                column: "id".into(),
                min_rows: 1,
                max_null_percent: 0.,
                unique: true,
                hours: 1,
            }),
        },
    }
}

fn finish(lease: Uuid) -> Update {
    Update::Finish {
        lease,
        check: IcebergCheck::default(),
    }
}

#[test]
fn a_replacement_owner_fences_the_old_lease_and_only_records_one_result() {
    let mut record = Record::default();
    let id = Uuid::now_v7();
    let first = Uuid::now_v7();
    let second = Uuid::now_v7();
    let mut apply = |change, now, nonce| record.update(id, change, now, nonce).unwrap();
    apply(save(Uuid::nil()), 0, Uuid::now_v7());
    assert!(matches!(
        apply(Update::Claim, 0, first),
        Outcome::Claimed(_)
    ));
    assert!(matches!(apply(Update::Claim, 1, second), Outcome::Stale));
    assert!(matches!(
        apply(Update::Claim, LEASE_MS, second),
        Outcome::Claimed(_)
    ));
    assert!(matches!(
        apply(finish(first), LEASE_MS + 1, Uuid::now_v7()),
        Outcome::Stale
    ));
    assert!(matches!(
        apply(finish(second), LEASE_MS + 2, Uuid::now_v7()),
        Outcome::Saved
    ));
    assert_eq!(record.view.history.len(), 1);
    assert_eq!(record.view.next_ms, Some(LEASE_MS + 2 + 3_600_000));
}

#[test]
fn policy_change_invalidates_pending_results_and_concurrent_edits() {
    let mut record = Record::default();
    let id = Uuid::now_v7();
    let revision = Uuid::now_v7();
    let lease = Uuid::now_v7();
    record.update(id, save(Uuid::nil()), 0, revision).unwrap();
    record.update(id, Update::Claim, 1, lease).unwrap();
    record
        .update(id, save(revision), 2, Uuid::now_v7())
        .unwrap();
    for change in [save(revision), finish(lease)] {
        assert!(matches!(
            record.update(id, change, 3, Uuid::now_v7()).unwrap(),
            Outcome::Stale
        ));
    }
    assert!(record.view.history.is_empty());
    assert_eq!(record.view.audit.len(), 2);
}
