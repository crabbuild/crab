use super::*;

#[test]
fn unspecified_probe_addresses_use_matching_loopback_family() {
    assert_eq!(
        probe_address("0.0.0.0:8081".parse().unwrap()),
        "127.0.0.1:8081".parse().unwrap()
    );
    assert_eq!(
        probe_address("[::]:8081".parse().unwrap()),
        "[::1]:8081".parse().unwrap()
    );
}

#[test]
fn explicit_probe_address_is_preserved() {
    let address = "192.0.2.10:8081".parse().unwrap();
    assert_eq!(probe_address(address), address);
}

#[test]
fn connection_capacity_scales_without_exceeding_the_request_budget_multiplier() {
    assert_eq!(connection_capacity(8), 32);
    assert_eq!(connection_capacity(4096), 16_384);
}

#[test]
fn s3_protocol_limits_are_pinned_to_the_gateway_contract() {
    let config = gateway_s3_config();

    assert_eq!(config.xml_max_body_size, S3_XML_MAX_BODY_BYTES);
    assert_eq!(
        config.post_object_max_file_size,
        crate::content::MAX_PUT_OBJECT_BYTES
    );
    assert_eq!(config.form_max_field_size, S3_FORM_MAX_FIELD_BYTES);
    assert_eq!(config.form_max_fields_size, S3_FORM_MAX_FIELDS_BYTES);
    assert_eq!(config.form_max_parts, S3_FORM_MAX_PARTS);
    assert_eq!(
        config.presigned_url_max_skew_time_secs,
        S3_PRESIGNED_MAX_SKEW_SECONDS
    );
    assert!(!config.normalize_forward_slash_path);
}

#[test]
fn management_responses_are_non_cacheable_json() {
    for (status, body) in [
        (StatusCode::OK, b"{\"status\":\"ok\"}".as_slice()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            b"{\"status\":\"unavailable\"}".as_slice(),
        ),
    ] {
        let response = json_response(status, body);
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    }
}

#[test]
fn metrics_response_uses_prometheus_content_type_and_disables_caching() {
    let response = metrics_response("metric 1\n".to_owned());

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; version=0.0.4; charset=utf-8"
    );
}

#[test]
fn xml_body_query_flags_are_selected_without_matching_prefixes() {
    assert!(has_query_flag(&"/repo?delete".parse().unwrap(), "delete"));
    assert!(has_query_flag(
        &"/repo/key?tagging=".parse().unwrap(),
        "tagging"
    ));
    assert!(!has_query_flag(
        &"/repo?delete-marker".parse().unwrap(),
        "delete"
    ));
}

#[test]
fn buffered_xml_operations_get_idle_bounds_without_wrapping_streamed_uploads() {
    let headers = http::HeaderMap::new();
    assert!(needs_xml_body_timeout_parts(
        &Method::POST,
        &"/repo/key?uploadId=upload".parse().unwrap(),
        &headers,
    ));
    assert!(needs_xml_body_timeout_parts(
        &Method::PUT,
        &"/repo/key?tagging".parse().unwrap(),
        &headers,
    ));
    assert!(needs_xml_body_timeout_parts(
        &Method::POST,
        &"/repo?delete".parse().unwrap(),
        &headers,
    ));
    assert!(!needs_xml_body_timeout_parts(
        &Method::PUT,
        &"/repo/key".parse().unwrap(),
        &headers,
    ));
    assert!(!needs_xml_body_timeout_parts(
        &Method::PUT,
        &"/repo/key?partNumber=1&uploadId=upload".parse().unwrap(),
        &headers,
    ));

    let mut form_headers = http::HeaderMap::new();
    form_headers.insert(
        header::CONTENT_TYPE,
        "multipart/form-data; boundary=test".parse().unwrap(),
    );
    assert!(!needs_xml_body_timeout_parts(
        &Method::POST,
        &"/repo".parse().unwrap(),
        &form_headers,
    ));
}

#[test]
fn request_body_digest_can_only_be_finished_once() {
    use md5::Digest as _;

    let digest = RequestBodyDigest::new();
    digest.update(b"tagging body");
    let digests = digest.finish().unwrap();
    let expected: [u8; 16] = md5::Md5::digest(b"tagging body").into();
    assert_eq!(digests.md5, expected);
    assert!(digest.finish().is_none());
}

#[tokio::test]
async fn request_body_idle_timeout_stops_a_stalled_stream() {
    let body = http_body_util::StreamBody::new(futures_util::stream::pending::<
        std::result::Result<http_body::Frame<Bytes>, std::io::Error>,
    >());
    let error = body_with_idle_timeout(body, Duration::from_millis(1))
        .collect()
        .await
        .unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
}

#[tokio::test]
async fn request_body_idle_timeout_preserves_data_and_trailers() {
    let mut trailers = http::HeaderMap::new();
    trailers.insert("x-test-trailer", "present".parse().unwrap());
    let body = http_body_util::StreamBody::new(futures_util::stream::iter([
        Ok::<_, std::io::Error>(http_body::Frame::data(Bytes::from_static(b"body"))),
        Ok::<_, std::io::Error>(http_body::Frame::trailers(trailers.clone())),
    ]));

    let collected = body_with_idle_timeout(body, Duration::from_secs(1))
        .collect()
        .await
        .unwrap();

    assert_eq!(collected.trailers(), Some(&trailers));
    assert_eq!(collected.to_bytes(), Bytes::from_static(b"body"));
}
