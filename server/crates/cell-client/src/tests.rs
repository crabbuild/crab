use super::*;

#[test]
fn minimum_is_bound_to_the_observed_target() {
    let reply = Reply {
        revision: 7,
        rejected: false,
        output: 8.into(),
    };
    let (value, receipt) = decode::<u32>(Address::Directory, reply).unwrap();
    assert_eq!(value, 8);
    assert!(receipt.minimum(Address::Billing).is_err());
    let minimum = receipt.minimum(Address::Directory).unwrap();
    let bytes = Delivery::Once
        .encode(Address::Directory, 1, (), Some(minimum))
        .unwrap();
    let request: Request = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(request.minimum, Some(7));
    assert!(request.mutation.is_none());
}

#[test]
fn request_bound_includes_envelope_bytes() {
    let encode = |size| Delivery::Once.encode(Address::Directory, 1, "x".repeat(size), None);
    let limit = MAX_REQUEST_BYTES - encode(0).unwrap().len();
    assert_eq!(encode(limit).unwrap().len(), MAX_REQUEST_BYTES);
    assert!(matches!(encode(limit + 1), Err(EncodeError::Limit)));
}

#[test]
fn only_opted_in_reads_retry_ambiguous_failures() {
    let mut headers = HeaderMap::new();
    let retry = |headers: &HeaderMap, mutation, snapshot| {
        Retry::unavailable(StatusCode::SERVICE_UNAVAILABLE, headers, mutation, snapshot)
    };
    assert_eq!(retry(&headers, false, false), Retry::Stop);
    assert_eq!(retry(&headers, true, false), Retry::Immediate);
    assert_eq!(retry(&headers, false, true), Retry::AfterDelay);
    headers.insert(RETRY_AFTER, "1".parse().unwrap());
    assert_eq!(retry(&headers, false, true), Retry::Stop);
    headers.insert("x-cellule-overload", "cell".parse().unwrap());
    assert_eq!(retry(&headers, false, false), Retry::AfterDelay);
    assert_eq!(retry(&headers, false, true), Retry::Stop);
    assert_eq!(retry(&headers, true, false), Retry::AfterDelay);
}
