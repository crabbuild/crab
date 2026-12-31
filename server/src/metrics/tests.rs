use super::*;
use http_body_util::BodyExt as _;

fn snapshot() -> RuntimeSnapshot {
    RuntimeSnapshot {
        repositories: 2,
        catalog_healthy: true,
        draining: false,
        receive_workers: 1,
        registry_retries: 2,
        admission_available: [16, 3, 8, 1, 12, 8, 2, 4, 4],
        admission_capacity: [16, 4, 8, 2, 12, 8, 2, 4, 4],
    }
}

#[test]
fn sql_phase_duration_includes_failed_attempts() {
    let metrics = Metrics::new().unwrap();
    for (phase, name) in [
        (SqlPhase::Admission, "admission"),
        (SqlPhase::Planning, "planning"),
        (SqlPhase::Execution, "execution"),
        (SqlPhase::Publication, "publication"),
        (SqlPhase::Recovery, "recovery"),
    ] {
        metrics.start_sql(phase).finish(true);
        metrics.start_sql(phase).finish(false);
        drop(metrics.start_sql(phase));
        let rendered = metrics.render(snapshot());
        for (outcome, count) in [("ok", 1), ("error", 2)] {
            let expected = format!(
                r#"crab_iceberg_sql_phase_seconds_count{{phase="{name}",outcome="{outcome}"}} {count}"#
            );
            assert!(rendered.lines().any(|line| line == expected), "{expected}");
        }
    }
}

#[test]
fn missed_agent_wakes_count_notifications_by_local_reason() {
    let metrics = Metrics::new().unwrap();
    metrics.missed_agent_wakes(AgentWakeMiss::Lagged, 3);
    metrics.missed_agent_wakes(AgentWakeMiss::Capacity, 1);
    let report = metrics.render(snapshot());
    for (reason, count) in [
        ("lagged", 3),
        ("capacity", 1),
        ("repository", 0),
        ("admission", 0),
    ] {
        let sample = format!("crab_agent_missed_wakes_total{{reason=\"{reason}\"}} {count}");
        assert!(report.lines().any(|line| line == sample), "{sample}");
    }
}

#[test]
fn only_dropped_agent_writes_need_reconciliation() {
    let metrics = Metrics::new().unwrap();
    let write = metrics.agent_write(AgentWrite::Draft);
    metrics.agent_write(AgentWrite::Draft).confirmed();
    let sample = r#"crab_agent_unconfirmed_writes_total{operation="draft"}"#;
    assert!(metrics.render(snapshot()).contains(&format!("{sample} 0")));
    drop(write);
    assert!(metrics.render(snapshot()).contains(&format!("{sample} 1")));
}

#[test]
fn cancelled_agent_attempt_releases_capacity_and_counts_uncertain_gateway_work() {
    let metrics = Metrics::new().unwrap();
    let attempt = metrics.agent_attempt(Some(Duration::from_millis(5)), false);
    let call = metrics.agent_call(25);
    let active = metrics.render(snapshot());
    assert!(active.contains("crab_agent_active_attempts 1"));
    assert!(active.contains("crab_agent_unconfirmed_calls_total 0"));
    drop(call);
    drop(attempt);
    let finished = metrics.render(snapshot());
    assert!(finished.contains("crab_agent_active_attempts 0"));
    assert!(finished.contains("crab_agent_attempt_seconds_count 1"));
    assert!(finished.contains("crab_agent_unconfirmed_calls_total 1"));
    assert!(finished.contains("crab_agent_decision_microusd_total 0"));
}

#[test]
fn git_cache_counts_misses_and_shared_fills_by_operation() {
    use crab_remote_git::{CacheAccess, CacheOutcome, RemoteGitMetrics};
    let metrics = Metrics::new().unwrap();
    metrics.record_cache(CacheAccess::TreeMetadata, CacheOutcome::Miss, 5);
    metrics.record_cache(CacheAccess::ObjectRead, CacheOutcome::Coalesced, 2);
    let rendered = metrics.render(snapshot());
    assert!(rendered.contains(
        r#"crab_git_cache_events_total{operation="tree",class="blob_metadata",outcome="miss"} 5"#
    ));
    assert!(rendered.contains(
        r#"crab_git_cache_events_total{operation="read",class="object",outcome="coalesced"} 2"#
    ));
}

#[test]
fn git_metrics_keep_checksum_bytes_and_active_producer_lifetimes_separate() {
    use crab_remote_git::{MetricKind, MetricObservation, RemoteGitMetrics};

    let metrics = Metrics::new().unwrap();
    for (kind, value, duration) in [
        (
            MetricKind::CacheVerification,
            4096,
            Some(Duration::from_millis(2)),
        ),
        (MetricKind::BlameProducer, 1, None),
    ] {
        metrics.record(MetricObservation {
            kind,
            value,
            duration,
            outcome: None,
            cache: None,
        });
    }
    let started = metrics.render(snapshot());
    assert!(started.contains("crab_git_active_blame_producers 1"));
    metrics.record(MetricObservation {
        kind: MetricKind::BlameProducer,
        value: 1,
        duration: Some(Duration::from_millis(3)),
        outcome: None,
        cache: None,
    });
    let finished = metrics.render(snapshot());
    assert!(finished.contains("crab_git_active_blame_producers 0"));
    assert!(finished.contains("crab_git_blame_producers_total 1"));
    assert!(finished.contains("crab_git_cache_verification_bytes_total 4096"));
}

#[tokio::test]
async fn completed_request_exports_bounded_full_body_metrics() {
    let metrics = Metrics::new().unwrap();
    let observation = metrics.start_request(&Method::GET).response(StatusCode::OK);
    let body = Body::new(ObservedBody::new(Body::from("response"), observation));
    assert!(
        metrics
            .render(snapshot())
            .contains("crab_server_active_sized_response_bytes{method=\"get\"} 8")
    );
    assert_eq!(
        body.collect().await.unwrap().to_bytes(),
        Bytes::from_static(b"response")
    );
    let rendered = metrics.render(snapshot());
    assert!(rendered.contains("crab_server_requests_total{method=\"get\",outcome=\"2xx\"} 1"));
    assert!(rendered.contains("crab_server_in_flight_requests{method=\"get\"} 0"));
    assert!(rendered.contains("crab_server_active_sized_response_bytes{method=\"get\"} 0"));
    assert!(rendered.contains("crab_server_request_duration_seconds_count{method=\"get\"} 1"));
}

#[test]
fn dropped_response_body_records_abort_and_releases_in_flight_gauge() {
    let metrics = Metrics::new().unwrap();
    let observation = metrics.start_request(&Method::GET).response(StatusCode::OK);
    drop(ObservedBody::new(Body::from("response"), observation));

    let rendered = metrics.render(snapshot());
    assert!(rendered.contains("crab_server_response_body_aborts_total{method=\"get\"} 1"));
    assert!(rendered.contains("crab_server_active_sized_response_bytes{method=\"get\"} 0"));
    assert!(rendered.contains("crab_server_in_flight_requests{method=\"get\"} 0"));
}

#[tokio::test]
async fn failed_response_body_records_stream_error() {
    let metrics = Metrics::new().unwrap();
    let observation = metrics.start_request(&Method::GET).response(StatusCode::OK);
    let stream =
        futures_util::stream::iter([Err::<Bytes, _>(std::io::Error::other("stream failed"))]);
    let mut body = Body::new(ObservedBody::new(Body::from_stream(stream), observation));

    assert!(body.frame().await.unwrap().is_err());
    let rendered = metrics.render(snapshot());
    assert!(rendered.contains("crab_server_response_body_errors_total{method=\"get\"} 1"));
    assert!(rendered.contains("crab_server_in_flight_requests{method=\"get\"} 0"));
}

#[test]
fn request_cancelled_before_response_is_counted_and_released() {
    let metrics = Metrics::new().unwrap();
    drop(metrics.start_request(&Method::PUT));

    let rendered = metrics.render(snapshot());
    assert!(
        rendered.contains("crab_server_requests_total{method=\"put\",outcome=\"cancelled\"} 1")
    );
    assert!(rendered.contains("crab_server_in_flight_requests{method=\"put\"} 0"));
}

#[test]
fn webhook_metrics_record_attempts_latency_and_queue_state() {
    let metrics = Metrics::new().unwrap();
    metrics.record_webhook_attempt(
        WebhookAttemptStatus::TransientFailure,
        WebhookHttpClass::Http429,
        Some(Duration::from_millis(250)),
    );
    metrics.record_webhook_attempt(
        WebhookAttemptStatus::PermanentFailure,
        WebhookHttpClass::Http4xx,
        Some(Duration::from_millis(50)),
    );
    metrics.set_webhook_queue_state(4, 12.5, 1);

    let rendered = metrics.render(snapshot());
    assert!(rendered.contains(
        "crab_server_webhook_delivery_attempts_total{status=\"transient_failure\",http_class=\"429\"} 1"
    ));
    assert!(rendered.contains(
        "crab_server_webhook_delivery_attempts_total{status=\"permanent_failure\",http_class=\"4xx\"} 1"
    ));
    assert!(rendered.contains("crab_server_webhook_delivery_latency_seconds_count 2"));
    assert!(rendered.contains("crab_server_webhook_queue_depth 4"));
    assert!(rendered.contains("crab_server_webhook_oldest_due_age_seconds 12.5"));
    assert!(rendered.contains("crab_server_webhook_circuits_open 1"));
}

#[test]
fn registry_pressure_uses_bounded_status_labels() {
    let metrics = Metrics::new().unwrap();
    for status in [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::OK,
    ] {
        metrics.registry_response(status);
    }
    metrics.registry_wait(Duration::from_millis(20));
    metrics.registry_retention_failure();
    let rendered = metrics.render(snapshot());
    for status in ["429", "503", "other_5xx", "other"] {
        assert!(rendered.contains(&format!(
            r#"crab_registry_responses_total{{status="{status}"}} 1"#
        )));
    }
    assert!(rendered.contains("crab_registry_admission_wait_seconds_count 1"));
    assert!(rendered.contains("crab_registry_retention_failures_total 1"));
    assert!(rendered.contains("crab_registry_cell_retries_total 2"));
}

#[test]
fn fetch_metrics_separate_producers_and_phases_by_route() {
    let metrics = Metrics::new().unwrap();
    metrics.fetch(true).producer(PackClass::Candidate);
    metrics.fetch(false).producer(PackClass::Native);
    drop(metrics.fetch(true).start(FetchPhase::Generate));
    drop(metrics.fetch(false).start(FetchPhase::Wait));
    let rendered = metrics.render(snapshot());
    for expected in [
        r#"crab_git_pack_producers_total{route="forwarded",selection="planned",class="candidate"} 1"#,
        r#"crab_git_pack_producers_total{route="local",selection="native",class="native"} 1"#,
        r#"crab_git_fetch_phase_seconds_count{route="forwarded",phase="generate"} 1"#,
        r#"crab_git_fetch_phase_seconds_count{route="local",phase="shared_wait"} 1"#,
    ] {
        assert!(rendered.lines().any(|line| line == expected), "{expected}");
    }
}

#[cfg(feature = "git-assembly-qualification")]
#[test]
fn delegated_assembly_counts_completion_separately_from_admission_and_retry() {
    let metrics = Metrics::new().unwrap();
    for event in [
        AssemblyEvent::Offered,
        AssemblyEvent::Accepted,
        AssemblyEvent::Completed,
        AssemblyEvent::Rebuilt,
        AssemblyEvent::Refused,
        AssemblyEvent::WorkerCancelled,
    ] {
        metrics.assembly(event);
    }
    let rendered = metrics.render(snapshot());
    for event in [
        "offered",
        "accepted",
        "completed_remote",
        "rebuilt_local",
        "refused",
        "worker_cancelled",
    ] {
        let expected = format!(r#"crab_git_assembly_events_total{{event="{event}"}} 1"#);
        assert!(rendered.lines().any(|line| line == expected), "{expected}");
    }
}
