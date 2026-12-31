use serde_json::{Value, json};
use uuid::Uuid;

use super::{builder::Built, *};

struct Table {
    repository: Uuid,
    table: Uuid,
    metadata: TableMetadata,
}

fn schema() -> Value {
    json!({
        "type": "struct",
        "schema-id": 0,
        "identifier-field-ids": [],
        "fields": [
            {"id": 1, "name": "id", "type": "long", "required": true},
            {"id": 2, "name": "event", "type": "string", "required": false},
            {"id": 3, "name": "tags", "required": false, "type": {
                "type": "list", "element-id": 4, "element": "string", "element-required": false
            }}
        ]
    })
}

/// A create request as PyIceberg sends it.
fn create_request() -> CreateTable {
    serde_json::from_value(json!({
        "name": "events",
        "schema": schema(),
        "partition-spec": {"spec-id": 0, "fields": []},
        "write-order": {"order-id": 0, "fields": []},
        "properties": {"format-version": "2", "owner": "data"}
    }))
    .unwrap()
}

fn table() -> Table {
    let repository = Uuid::now_v7();
    let table = Uuid::now_v7();
    let metadata = TableMetadata::create(repository, table, &create_request(), 1_000).unwrap();
    Table {
        repository,
        table,
        metadata,
    }
}

fn snapshot(table: &Table, id: i64, parent: Option<i64>, sequence: i64, operation: &str) -> Value {
    let mut snapshot = json!({
        "snapshot-id": id,
        "sequence-number": sequence,
        "timestamp-ms": 2_000 + id,
        "manifest-list": format!("{}/metadata/snap-{id}.avro", table.metadata.location),
        "summary": {"operation": operation},
        "schema-id": 0
    });
    if let Some(parent) = parent {
        snapshot["parent-snapshot-id"] = parent.into();
    }
    snapshot
}

fn append(table: &Table, id: i64, parent: Option<i64>, sequence: i64) -> Value {
    json!([
        {"action": "add-snapshot", "snapshot": snapshot(table, id, parent, sequence, "append")},
        {"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": id}
    ])
}

fn commit(
    table: &Table,
    base: &TableMetadata,
    updates: Value,
) -> Result<Option<Built>, CatalogError> {
    let mut builder = Builder::new(base.clone(), table.repository, 9_000);
    for update in serde_json::from_value::<Vec<Update>>(updates).unwrap() {
        builder.apply(update)?;
    }
    builder.finish()
}

fn committed(table: &Table, base: &TableMetadata, updates: Value) -> TableMetadata {
    commit(table, base, updates).unwrap().unwrap().metadata
}

fn requirement(value: Value) -> Requirement {
    serde_json::from_value(value).unwrap()
}

#[test]
fn create_assigns_the_location_and_initial_ids_and_disables_gc() {
    let table = table();
    let encoded: Value = serde_json::from_slice(&table.metadata.to_bytes().unwrap()).unwrap();
    assert_eq!(
        (
            encoded["location"].as_str(),
            encoded["current-schema-id"].as_i64(),
            encoded["default-spec-id"].as_i64(),
            encoded["default-sort-order-id"].as_i64(),
            encoded["last-column-id"].as_i64(),
            encoded["last-partition-id"].as_i64(),
            encoded["current-snapshot-id"].as_i64(),
            &encoded["properties"],
        ),
        (
            Some(tree::table_location(table.repository, table.table).as_str()),
            Some(0),
            Some(0),
            Some(0),
            Some(4),
            Some(999),
            Some(-1),
            &json!({"gc.enabled": "false", "owner": "data"}),
        )
    );
}

#[test]
fn a_staged_create_commit_builds_the_same_metadata_as_a_direct_create() {
    let table = table();
    let created = &table.metadata;
    // PyIceberg's initial changes for a staged table.
    let updates = json!([
        {"action": "assign-uuid", "uuid": table.table},
        {"action": "upgrade-format-version", "format-version": 2},
        {"action": "add-schema", "schema": created.schemas[0], "last-column-id": 4},
        {"action": "set-current-schema", "schema-id": -1},
        {"action": "add-spec", "spec": created.partition_specs[0]},
        {"action": "set-default-spec", "spec-id": -1},
        {"action": "add-sort-order", "sort-order": created.sort_orders[0]},
        {"action": "set-default-sort-order", "sort-order-id": -1},
        {"action": "set-location", "location": created.location},
        {"action": "set-properties", "updates": created.properties}
    ]);
    let mut builder = Builder::empty(
        table.repository,
        table.table,
        created.location.clone(),
        1_000,
    );
    for update in serde_json::from_value::<Vec<Update>>(updates).unwrap() {
        builder.apply(update).unwrap();
    }
    let staged = builder.finish().unwrap().unwrap().metadata;
    assert_eq!(
        serde_json::to_value(&staged).unwrap(),
        serde_json::to_value(created).unwrap()
    );
}

#[test]
fn an_append_moves_main_and_records_the_snapshot_log() {
    let table = table();
    let metadata = committed(&table, &table.metadata, append(&table, 7, None, 1));
    assert_eq!(
        (
            metadata.current_snapshot_id,
            metadata.last_sequence_number,
            metadata.last_updated_ms,
            metadata.snapshot_log,
        ),
        (
            Some(7),
            1,
            2_007,
            vec![SnapshotLogEntry {
                timestamp_ms: 2_007,
                snapshot_id: 7
            }],
        )
    );
}

#[test]
fn requirements_fail_when_the_table_moved() {
    let table = table();
    let metadata = committed(&table, &table.metadata, append(&table, 7, None, 1));
    let base = Some(&metadata);
    let failures = [
        json!({"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": null}),
        json!({"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": 6}),
        json!({"type": "assert-table-uuid", "uuid": Uuid::now_v7()}),
        json!({"type": "assert-create"}),
        json!({"type": "assert-current-schema-id", "current-schema-id": 1}),
    ];
    for failure in failures {
        assert!(
            matches!(
                check(base, &requirement(failure.clone())),
                Err(CatalogError::CommitFailed(_))
            ),
            "{failure}"
        );
    }
    let passes = [
        json!({"type": "assert-ref-snapshot-id", "ref": "main", "snapshot-id": 7}),
        json!({"type": "assert-ref-snapshot-id", "ref": "audit"}),
        json!({"type": "assert-table-uuid", "uuid": table.table}),
        json!({"type": "assert-last-assigned-field-id", "last-assigned-field-id": 4}),
        json!({"type": "assert-default-spec-id", "default-spec-id": 0}),
    ];
    for pass in passes {
        assert!(check(base, &requirement(pass.clone())).is_ok(), "{pass}");
    }
    assert!(check(None, &requirement(json!({"type": "assert-create"}))).is_ok());
}

#[test]
fn updates_cannot_move_files_out_of_table_storage_or_enable_gc() {
    let table = table();
    let mut outside = snapshot(&table, 7, None, 1, "append");
    outside["manifest-list"] = json!("s3://elsewhere/metadata/snap-7.avro");
    let refused = [
        json!({"action": "set-properties", "updates": {"gc.enabled": "true"}}),
        json!({"action": "remove-properties", "removals": ["gc.enabled"]}),
        json!({"action": "set-properties", "updates": {"write.data.path": "s3://elsewhere"}}),
        json!({"action": "set-location", "location": "s3://elsewhere/table"}),
        json!({"action": "assign-uuid", "uuid": Uuid::now_v7()}),
        json!({"action": "upgrade-format-version", "format-version": 4}),
        json!({"action": "add-snapshot", "snapshot": outside}),
        json!({"action": "add-encryption-key", "encryption-key": {
            "key-id": "k", "encrypted-key-metadata": "ZmFrZQ=="
        }}),
    ];
    for update in refused {
        assert!(
            matches!(
                commit(&table, &table.metadata, json!([update.clone()])),
                Err(CatalogError::BadRequest(_))
            ),
            "{update}"
        );
    }
}

#[test]
fn updates_that_restate_the_table_change_nothing() {
    let table = table();
    let updates = json!([
        {"action": "assign-uuid", "uuid": table.table},
        {"action": "upgrade-format-version", "format-version": 2},
        {"action": "set-location", "location": format!("{}/", table.metadata.location)},
        {"action": "set-properties", "updates": {"owner": "data"}},
        {"action": "remove-properties", "removals": ["absent"]}
    ]);
    assert!(commit(&table, &table.metadata, updates).unwrap().is_none());
}

#[test]
fn snapshots_a_commit_replaces_leave_the_snapshot_log() {
    let table = table();
    // An overwrite commits a delete and an append; only the append was ever current.
    let updates = json!([
        {"action": "add-snapshot", "snapshot": snapshot(&table, 7, None, 1, "delete")},
        {"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": 7},
        {"action": "add-snapshot", "snapshot": snapshot(&table, 8, Some(7), 2, "append")},
        {"action": "set-snapshot-ref", "ref-name": "main", "type": "branch", "snapshot-id": 8}
    ]);
    let metadata = committed(&table, &table.metadata, updates);
    let logged: Vec<i64> = metadata
        .snapshot_log
        .iter()
        .map(|entry| entry.snapshot_id)
        .collect();
    assert_eq!(logged, [8]);
}

#[test]
fn removing_snapshots_drops_their_refs_and_earlier_history() {
    let table = table();
    let first = committed(&table, &table.metadata, append(&table, 7, None, 1));
    let tagged = committed(
        &table,
        &first,
        json!([{"action": "set-snapshot-ref", "ref-name": "audit", "type": "tag", "snapshot-id": 7}]),
    );
    let second = committed(&table, &tagged, append(&table, 8, Some(7), 2));
    let removed = committed(
        &table,
        &second,
        json!([{"action": "remove-snapshots", "snapshot-ids": [7]}]),
    );
    let logged: Vec<i64> = removed
        .snapshot_log
        .iter()
        .map(|entry| entry.snapshot_id)
        .collect();
    assert_eq!(
        (removed.refs.keys().cloned().collect::<Vec<_>>(), logged),
        (vec!["main".to_owned()], vec![8])
    );
}

#[test]
fn partition_fields_get_ids_after_the_last_assigned() {
    let table = table();
    let updates = json!([
        {"action": "add-spec", "spec": {"fields": [
            {"source-id": 1, "transform": "bucket[16]", "name": "id_bucket"}
        ]}},
        {"action": "set-default-spec", "spec-id": -1}
    ]);
    let metadata = committed(&table, &table.metadata, updates);
    assert_eq!(
        (
            metadata.default_spec_id,
            metadata.last_partition_id,
            &metadata.partition_specs[1]["fields"][0]["field-id"],
        ),
        (1, 1000, &json!(1000))
    );
}

#[test]
fn partition_fields_must_reference_current_columns() {
    let table = table();
    let updates = json!([{"action": "add-spec", "spec": {"fields": [
        {"source-id": 99, "transform": "identity", "name": "missing"}
    ]}}]);
    assert!(matches!(
        commit(&table, &table.metadata, updates),
        Err(CatalogError::BadRequest(_))
    ));
}

#[test]
fn the_metadata_log_keeps_the_newest_versions() {
    let mut metadata = table().metadata;
    metadata
        .properties
        .insert(PREVIOUS_VERSIONS_MAX.to_owned(), "2".to_owned());
    for version in 0..3 {
        metadata.record_previous(format!("v{version}"), version);
    }
    let files: Vec<&str> = metadata
        .metadata_log
        .iter()
        .map(|entry| entry.metadata_file.as_str())
        .collect();
    assert_eq!(files, ["v1", "v2"]);
}

#[test]
fn snapshots_keep_fields_the_catalog_does_not_interpret() {
    let table = table();
    let mut extended = snapshot(&table, 7, None, 1, "append");
    extended["added-rows"] = json!(5);
    let metadata = committed(
        &table,
        &table.metadata,
        json!([{"action": "add-snapshot", "snapshot": extended}]),
    );
    let reparsed = TableMetadata::parse(&metadata.to_bytes().unwrap()).unwrap();
    let encoded = serde_json::to_value(&reparsed.snapshots[0]).unwrap();
    assert_eq!(encoded["added-rows"], json!(5));
}

#[test]
fn creation_refuses_other_format_versions_and_locations() {
    let repository = Uuid::now_v7();
    let mut request = create_request();
    request
        .properties
        .insert("format-version".to_owned(), "1".to_owned());
    assert!(TableMetadata::create(repository, Uuid::now_v7(), &request, 0).is_err());
    let mut request = create_request();
    request.location = Some("s3://elsewhere/events".to_owned());
    assert!(TableMetadata::create(repository, Uuid::now_v7(), &request, 0).is_err());
}

#[test]
fn v3_upgrade_preserves_old_snapshots_and_checks_new_row_ranges() {
    let table = table();
    let old = snapshot(&table, 1, None, 1, "append");
    let metadata = commit(
        &table,
        &table.metadata,
        json!([
            {"action": "add-snapshot", "snapshot": old},
            {"action": "upgrade-format-version", "format-version": 3},
        ]),
    )
    .unwrap()
    .unwrap()
    .metadata;
    assert_eq!(metadata.format_version, 3);
    assert_eq!(metadata.next_row_id, Some(0));
    assert_eq!(metadata.snapshots[0].first_row_id, None);
    let mut new = snapshot(&table, 2, Some(1), 2, "append");
    new["first-row-id"] = json!(0);
    new["added-rows"] = json!(5);
    let metadata = commit(
        &table,
        &metadata,
        json!([{"action": "add-snapshot", "snapshot": new}]),
    )
    .unwrap()
    .unwrap()
    .metadata;
    assert_eq!(metadata.next_row_id, Some(5));
    let mut stale = snapshot(&table, 3, Some(2), 3, "append");
    stale["first-row-id"] = json!(0);
    stale["added-rows"] = json!(1);
    assert!(matches!(
        commit(
            &table,
            &metadata,
            json!([{"action": "add-snapshot", "snapshot": stale}])
        ),
        Err(CatalogError::CommitFailed(_))
    ));
}

#[test]
fn staged_create_can_add_an_unpartitioned_spec_before_selecting_schema() {
    let table = table();
    let mut builder = Builder::empty(
        table.repository,
        table.table,
        table.metadata.location.clone(),
        0,
    );
    for update in serde_json::from_value::<Vec<Update>>(json!([
        {"action": "upgrade-format-version", "format-version": 3},
        {"action": "add-schema", "schema": table.metadata.schemas[0]},
        {"action": "add-spec", "spec": {"spec-id": 0, "fields": []}},
        {"action": "set-default-spec", "spec-id": -1},
        {"action": "add-sort-order", "sort-order": {"order-id": 0, "fields": []}},
        {"action": "set-default-sort-order", "sort-order-id": -1},
        {"action": "set-current-schema", "schema-id": -1}
    ]))
    .unwrap()
    {
        builder.apply(update).unwrap();
    }
    let metadata = builder.finish().unwrap().unwrap().metadata;
    assert_eq!(metadata.default_spec_id, 0);
}

#[test]
fn new_lineage_snapshot_cannot_lose_its_parent_in_the_same_commit() {
    let table = table();
    let old = snapshot(&table, 1, None, 1, "append");
    let mut child = snapshot(&table, 2, Some(1), 2, "delete");
    child["first-row-id"] = json!(0);
    child["added-rows"] = json!(1);
    let updates = json!([
        {"action":"add-snapshot","snapshot":old},
        {"action":"upgrade-format-version","format-version":3},
        {"action":"add-snapshot","snapshot":child},
        {"action":"remove-snapshots","snapshot-ids":[1]}
    ]);
    assert!(
        matches!(commit(&table,&table.metadata,updates),Err(CatalogError::BadRequest(message)) if message.contains("retained parent"))
    );
}

#[test]
fn schema_history_preserves_nested_field_identity_and_initial_defaults() {
    let table = table();
    let mut base = table.metadata.clone();
    base.format_version = 3;
    base.next_row_id = Some(0);
    base.schemas[0]["fields"][2]["type"]["element"] = json!({
        "type":"struct", "fields":[
            {"id":5,"name":"value","required":false,"type":"decimal(8, 2)","initial-default":"-1.20","write-default":"0.00"}
        ]
    });
    base.last_column_id = 5;
    let mut next = base.schemas[0].clone();
    next["schema-id"] = json!(1);
    let child = &mut next["fields"][2]["type"]["element"]["fields"][0];
    child["type"] = json!("decimal(18,2)");
    child["name"] = json!("price");
    child["write-default"] = json!("9.99");
    let changes = |schema: &Value| {
        json!([
            {"action":"add-schema","schema":schema},
            {"action":"set-current-schema","schema-id":-1}
        ])
    };
    let mut accepted = committed(&table, &base, changes(&next));
    accepted.schemas.reverse();
    accepted.validate_managed_storage(table.repository).unwrap();
    for (key, value) in [
        ("initial-default", json!("1.20")),
        ("initial-default", Value::Null),
        ("write-default", json!("0.001")),
        ("type", json!("decimal(6,2)")),
        ("required", json!(true)),
        ("id", json!(4)),
    ] {
        let mut bad = next.clone();
        bad["fields"][2]["type"]["element"]["fields"][0][key] = value;
        assert!(
            commit(&table, &base, changes(&bad)).is_err(),
            "{key}: {bad}"
        );
    }
    let nested = next["fields"][2]["type"]["element"]["fields"]
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap();
    next["fields"].as_array_mut().unwrap().push(nested);
    assert!(commit(&table, &base, changes(&next)).is_err());
}

#[test]
fn schema_changes_protect_retired_ids_and_required_additions() {
    let table = table();
    let mut next = schema();
    next["fields"].as_array_mut().unwrap().pop();
    let base = committed(
        &table,
        &table.metadata,
        json!([
            {"action":"upgrade-format-version","format-version":3},
            {"action":"add-schema","schema":next},{"action":"set-current-schema","schema-id":-1},
            {"action":"remove-schemas","schema-ids":[0]}
        ]),
    );
    for (id, initial, write, ok) in [
        (4, Some(1), Some(1), false),
        (5, None, Some(1), false),
        (5, Some(1), None, false),
        (5, Some(1), Some(2), true),
        (2147483540, Some(1), Some(1), false),
    ] {
        let mut proposed = next.clone();
        let mut field = json!({"id":id,"name":"extra","type":"int","required":true});
        if let Some(v) = initial {
            field["initial-default"] = json!(v);
        }
        if let Some(v) = write {
            field["write-default"] = json!(v);
        }
        proposed["fields"].as_array_mut().unwrap().push(field);
        let changes = json!([{"action":"add-schema","schema":proposed},
            {"action":"set-current-schema","schema-id":-1}]);
        assert_eq!(commit(&table, &base, changes).is_ok(), ok, "{proposed}");
    }
}

#[test]
fn typed_collection_defaults_reject_invalid_keys_elements_and_nested_values() {
    let ty = json!({"type":"map","key-id":6,"key":"int","value-id":7,"value-required":true,
        "value":{"type":"list","element-id":8,"element":"long","element-required":true}});
    for (value, ok) in [
        (json!({"keys":[1],"values":[[1,2]]}), true),
        (json!({"keys":[1,1],"values":[[],[]]}), false),
        (json!({"keys":[1],"values":[[null]]}), false),
        (json!({"keys":[1],"values":[null]}), false),
        (json!({"keys":["1"],"values":[[]]}), false),
        (json!({"keys":[1],"values":[]}), false),
    ] {
        let mut proposed = schema();
        proposed["fields"].as_array_mut().unwrap().push(json!({
            "id":5,"name":"map","type":ty,"required":false,"write-default":value
        }));
        assert_eq!(schema::columns(&proposed).is_ok(), ok, "{value}");
    }
}

#[test]
fn date_default_promotes_only_to_the_same_local_midnight_without_bucket_changes() {
    let table = table();
    let mut base = table.metadata.clone();
    base.format_version = 3;
    base.next_row_id = Some(0);
    base.schemas[0]["fields"][1]["type"] = json!("date");
    base.schemas[0]["fields"][1]["initial-default"] = json!("1969-12-31");
    let changes = |default: &str| {
        let mut proposed = base.schemas[0].clone();
        proposed["fields"][1]["type"] = json!("timestamp_ns");
        proposed["fields"][1]["initial-default"] = json!(default);
        json!([{"action":"add-schema","schema":proposed},{"action":"set-current-schema","schema-id":-1}])
    };
    let valid = changes("1969-12-31T00:00:00");
    assert!(commit(&table, &base, changes("1969-12-31T00:00:00.000000001")).is_err());
    let result = committed(&table, &base, valid.clone());
    assert!(
        commit(
            &table,
            &result,
            json!([{"action":"set-current-schema","schema-id":0}])
        )
        .is_err()
    );
    base.partition_specs[0]["fields"] =
        json!([{"field-id":1000,"source-id":2,"transform":"bucket[16]","name":"bucket"}]);
    assert!(commit(&table, &base, valid).is_err());
}

#[test]
fn parentless_snapshots_cannot_rewind_the_table_sequence() {
    let table = table();
    let first = committed(&table, &table.metadata, append(&table, 1, None, 2));
    for sequence in [0, 1, 2] {
        assert!(commit(&table, &first, append(&table, 2, None, sequence)).is_err());
    }
    let second = committed(&table, &first, append(&table, 2, Some(1), 3));
    for (first, last, valid) in [
        (0, 0, true),
        (1, 2, true),
        (2, 2, false),
        (2, 1, false),
        (1, 4, false),
        (-1, 2, false),
    ] {
        let mut imported = second.clone();
        imported.snapshots[0].sequence_number = first;
        imported.snapshots[1].sequence_number = last;
        assert_eq!(
            imported.validate_managed_storage(table.repository).is_ok(),
            valid,
            "{first} {last}"
        );
    }
}

#[test]
fn retained_snapshots_keep_their_schema_until_expired() {
    let table = table();
    let base = committed(&table, &table.metadata, append(&table, 1, None, 1));
    let mut next = schema();
    next["fields"][1]["name"] = json!("renamed");
    let changed = committed(
        &table,
        &base,
        json!([
            {"action":"add-schema","schema":next},
            {"action":"set-current-schema","schema-id":-1}
        ]),
    );
    let remove = json!({"action":"remove-schemas","schema-ids":[0]});
    assert!(commit(&table, &changed, json!([remove])).is_err());
    let expired = committed(
        &table,
        &changed,
        json!([
            {"action":"remove-snapshots","snapshot-ids":[1]},remove
        ]),
    );
    assert_eq!(expired.schemas.len(), 1);
}

#[test]
fn create_rebinds_nested_and_layout_ids_in_sibling_order() {
    let mut request = create_request();
    request.schema = json!({
        "schema-id": 8, "type":"struct", "identifier-field-ids":[0], "fields":[
            {"id":47, "name":"values", "required":false, "type":{
                "type":"map","key-id":5,"key":"string","value-id":9,"value-required":false,
                "value":{"type":"list","element-required":false,"element-id":4,"element":"long"}
            }},
            {"id":0, "name":"key", "required":true, "type":"long"}
        ]
    });
    request.partition_spec = Some(
        json!({"spec-id":9,"fields":[{"name":"key","field-id":2007,"source-id":0,"transform":"identity"}]}),
    );
    request.write_order = Some(
        json!({"order-id":7,"fields":[{"source-id":0,"transform":"identity","direction":"asc","null-order":"nulls-first"}]}),
    );
    let metadata = TableMetadata::create(Uuid::now_v7(), Uuid::now_v7(), &request, 1).unwrap();
    let schema = &metadata.schemas[0];
    let field = &schema["fields"][0];
    assert_eq!(
        json!([
            schema["schema-id"],
            field["id"],
            schema["fields"][1]["id"],
            field["type"]["key-id"],
            field["type"]["value-id"],
            field["type"]["value"]["element-id"],
            schema["identifier-field-ids"],
            metadata.last_column_id,
            metadata.default_spec_id,
            metadata.partition_specs[0]["fields"][0]["field-id"],
            metadata.partition_specs[0]["fields"][0]["source-id"],
            metadata.default_sort_order_id,
            metadata.sort_orders[0]["fields"][0]["source-id"]
        ]),
        json!([0, 1, 2, 3, 4, 5, [2], 5, 0, 1000, 2, 1, 2])
    );
}

#[test]
fn create_rejects_ambiguous_or_missing_source_ids_before_reassignment() {
    let mut request = create_request();
    request.schema["fields"][0]["id"] = json!(9);
    request.schema["fields"][1]["id"] = json!(9);
    assert!(TableMetadata::create(Uuid::now_v7(), Uuid::now_v7(), &request, 1).is_err());
    request.schema["fields"][1]["id"] = json!(2);
    // ID 1 will exist after assignment but is absent in the request.
    request.partition_spec =
        Some(json!({"fields":[{"name":"id","source-id":1,"transform":"identity"}]}));
    assert!(TableMetadata::create(Uuid::now_v7(), Uuid::now_v7(), &request, 1).is_err());
}

#[test]
fn identifiers_require_one_non_null_primitive_per_row_in_every_schema() {
    let mut request = create_request();
    request.schema["fields"][0]["type"] = json!({
        "type":"struct", "fields":[{"id":42,"name":"key","type":"long","required":true}]
    });
    request.schema["identifier-field-ids"] = json!([42]);
    let repository = Uuid::now_v7();
    let table = Uuid::now_v7();
    let metadata = TableMetadata::create(repository, table, &request, 1).unwrap();
    assert_eq!(metadata.schemas[0]["identifier-field-ids"], json!([4]));
    for ids in [
        json!([1]),
        json!([2]),
        json!([4, 4]),
        json!([6]),
        json!("4"),
    ] {
        let mut retained = metadata.clone();
        let mut previous = retained.schemas[0].clone();
        previous["schema-id"] = json!(1);
        previous["identifier-field-ids"] = ids.clone();
        assert!(schema::evolve(&metadata, &previous, true).is_err(), "{ids}");
        retained.schemas.push(previous);
        assert!(
            retained.validate_managed_storage(repository).is_err(),
            "{ids}"
        );
    }
    for ty in ["float", "double", "variant"] {
        request.schema["fields"][0]["type"]["fields"][0]["type"] = json!(ty);
        assert!(
            TableMetadata::create(repository, table, &request, 1).is_err(),
            "{ty}"
        );
    }
    request.schema["fields"][0]["type"]["fields"][0]["type"] = json!("long");
    request.schema["fields"][0]["required"] = json!(false);
    assert!(TableMetadata::create(repository, table, &request, 1).is_err());
    request.schema["fields"][0]["required"] = json!(true);
    for collection in [
        json!({"type":"list","element-id":6,"element-required":true,"element":request.schema["fields"][0]["type"]}),
        json!({"type":"map","key-id":42,"key":"string","value-id":7,"value-required":true,"value":"long"}),
    ] {
        request.schema["fields"][0]["type"] = collection;
        assert!(TableMetadata::create(repository, table, &request, 1).is_err());
    }
}

#[test]
fn implicit_main_survives_import_and_conflicting_main_is_rejected() {
    let table = table();
    let first = committed(&table, &table.metadata, append(&table, 7, None, 1));
    let next = committed(&table, &first, append(&table, 8, Some(7), 2));
    let mut raw = serde_json::to_value(&next).unwrap();
    raw.as_object_mut().unwrap().remove("refs");
    for refs in [None, Some(Value::Null), Some(json!({}))] {
        if let Some(refs) = refs {
            raw["refs"] = refs;
        }
        let imported = TableMetadata::parse(&serde_json::to_vec(&raw).unwrap()).unwrap();
        imported.validate_managed_storage(table.repository).unwrap();
        check(
            Some(&imported),
            &Requirement::AssertRefSnapshotId {
                reference: "main".into(),
                snapshot_id: Some(8),
            },
        )
        .unwrap();
    }
    for (kind, id) in [("tag", 8), ("branch", 7)] {
        raw["refs"] = json!({"main":{"type":kind,"snapshot-id":id}});
        let invalid = TableMetadata::parse(&serde_json::to_vec(&raw).unwrap()).unwrap();
        assert!(invalid.validate_managed_storage(table.repository).is_err());
    }
}

#[test]
fn retention_requires_positive_values_and_limits_tags_to_ref_age() {
    let table = table();
    let first = committed(&table, &table.metadata, append(&table, 7, None, 1));
    for (kind, property, value, valid) in [
        ("branch", "min-snapshots-to-keep", 0, false),
        ("branch", "max-snapshot-age-ms", -1, false),
        ("branch", "max-ref-age-ms", 0, false),
        ("tag", "min-snapshots-to-keep", 1, false),
        ("tag", "max-snapshot-age-ms", 1, false),
        ("tag", "max-ref-age-ms", 1, true),
        ("branch", "min-snapshots-to-keep", 1, true),
    ] {
        let updates = json!([{"action":"set-snapshot-ref","ref-name":"audit",
            "type":kind,"snapshot-id":7, (property): value}]);
        assert_eq!(
            commit(&table, &first, updates).is_ok(),
            valid,
            "{kind} {property}"
        );
    }
}

#[test]
fn evolved_partition_specs_reserve_explicit_ids_and_reject_exhaustion() {
    let table = table();
    let updates = json!([{"action":"add-spec","spec":{"fields":[
        {"name":"key","source-id":1,"transform":"identity"},
        {"name":"bucket","source-id":2,"field-id":1000,"transform":"bucket[16]"}
    ]}}]);
    let mut evolved = committed(&table, &table.metadata, updates.clone());
    assert_eq!(evolved.partition_specs[1]["fields"][0]["field-id"], 1001);
    assert_eq!(evolved.last_partition_id, 1001);
    evolved.last_partition_id = i32::MAX;
    assert!(commit(&table, &evolved, updates).is_err());
}

#[test]
fn registration_rejects_ambiguous_layout_ids() {
    let table = table();
    let mut imported = table.metadata.clone();
    imported
        .partition_specs
        .push(imported.partition_specs[0].clone());
    assert!(imported.validate_managed_storage(table.repository).is_err());
    let mut imported = table.metadata.clone();
    imported.sort_orders.push(imported.sort_orders[0].clone());
    assert!(imported.validate_managed_storage(table.repository).is_err());
    let mut imported = table.metadata.clone();
    imported.partition_specs[0]["fields"] = json!([
        {"name":"key","source-id":1,"field-id":1000,"transform":"identity"}
    ]);
    assert!(imported.validate_managed_storage(table.repository).is_err());
    imported.last_partition_id = 1000;
    imported.validate_managed_storage(table.repository).unwrap();
}

#[test]
fn browser_edits_preserve_nested_ids_and_reject_incompatible_updates() {
    let mut table = table();
    table.metadata.schemas[0]["fields"][2]["type"]["element"] = json!({
        "type":"struct", "fields":[{"id":5,"name":"count","required":false,"type":"int"}]
    });
    table.metadata.last_column_id = 5;
    let edit = |patches: Value| -> Result<TableMetadata, CatalogError> {
        let input: Vec<evolution::Patch> = serde_json::from_value(patches).unwrap();
        let mut builder = Builder::new(table.metadata.clone(), table.repository, 9_000);
        for update in evolution::updates(&table.metadata, &input)? {
            builder.apply(update)?;
        }
        Ok(builder.finish()?.unwrap().metadata)
    };
    let next = edit(json!([
        {"op":"rename","id":5,"name":"visits"},
        {"op":"promote","id":5,"data_type":"long"},
        {"op":"add","parent":4,"name":"region","data_type":"string","required":false}
    ]))
    .unwrap();
    assert_eq!(
        next.schemas[1]["fields"][2]["type"]["element"]["fields"],
        json!([
            {"id":5,"name":"visits","required":false,"type":"long"},
            {"id":6,"name":"region","required":false,"type":"string"}
        ])
    );
    for change in [
        json!({"op":"add","parent":5,"name":"region","data_type":"string","required":false}),
        json!({"op":"add","name":"id","data_type":"string","required":false}),
        json!({"op":"promote","id":5,"data_type":"string"}),
        json!({"op":"drop","id":4}),
        json!({"op":"add","name":"missing","data_type":"long","required":true}),
    ] {
        assert!(edit(json!([change])).is_err(), "{change}");
    }
}
