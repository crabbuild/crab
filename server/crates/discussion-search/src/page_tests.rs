use super::*;

#[derive(Deserialize, Serialize)]
struct Subject {
    kind: String,
    number: u64,
}

const WIRE: &str = r#"{"generation":"00000000-0000-0000-0000-000000000001","revision":4,"query":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","key":10,"subject":{"kind":"issue","number":3}}"#;

fn decode(json: &str) -> Result<Cursor<Subject>, &'static str> {
    Cursor::<Subject>::decode(&URL_SAFE_NO_PAD.encode(json), |s| s.number)
}

#[test]
fn integer_seek_round_trips_without_optional_expiry() {
    let cursor = decode(WIRE).unwrap();
    assert_eq!(cursor.key, Key::Integer(10));
    assert_eq!(cursor.encode().unwrap(), URL_SAFE_NO_PAD.encode(WIRE));
}

#[test]
fn cursor_is_bound_to_generation_revision_scope_sort_and_lock_expiry() {
    let mut cursor = decode(WIRE).unwrap();
    cursor.expires_at_ms = Some(30);
    let generation = cursor.generation;
    let digest = &cursor.query;
    assert!(!cursor.is_stale(generation, 4, digest, Sort::Created, 29));
    assert!(cursor.is_stale(Uuid::from_u128(2), 4, digest, Sort::Created, 29));
    assert!(cursor.is_stale(generation, 5, digest, Sort::Created, 29));
    assert!(cursor.is_stale(generation, 4, &"b".repeat(64), Sort::Created, 29));
    assert!(cursor.is_stale(generation, 4, digest, Sort::Relevance, 29));
    assert!(cursor.is_stale(generation, 4, digest, Sort::Created, 30));
}

#[test]
fn invalid_subject_unknown_fields_and_oversized_cursors_fail_closed() {
    assert!(decode(&WIRE.replace("number\":3", "number\":0")).is_err());
    assert!(decode(&WIRE.replacen('{', "{\"extra\":0,", 1)).is_err());
    assert!(Cursor::<Subject>::decode(&"a".repeat(1025), |s| s.number).is_err());
    assert!(serde_json::from_str::<ListParameters>(r#"{"public_reader":false}"#).is_err());
}
