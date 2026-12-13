use super::*;
use std::collections::BTreeMap;

const MONITORING_DOCS: &str =
    include_str!("../../../packages/web/content/docs/cli/cache-service/monitoring.mdx");
const RUNBOOK_DOCS: &str =
    include_str!("../../../packages/web/content/docs/cli/cache-service/runbooks.mdx");
const GRAFANA_DASHBOARD: &str =
    include_str!("../../../crab/deploy/cache-service/grafana-dashboard.json");
const KUBERNETES_SERVICE: &str =
    include_str!("../../../crab/deploy/cache-service/kubernetes/service.yaml");
const PROMETHEUS_RULES: &str =
    include_str!("../../../crab/deploy/cache-service/kubernetes/prometheus-rules.yaml");
const SERVICE_MONITOR: &str =
    include_str!("../../../crab/deploy/cache-service/kubernetes/service-monitor.yaml");

#[derive(Debug, serde::Deserialize)]
struct KubernetesServiceManifest {
    #[serde(rename = "apiVersion")]
    api_version: String,
    kind: String,
    metadata: ManifestMetadata,
    spec: KubernetesServiceSpec,
}

#[derive(Debug, serde::Deserialize)]
struct ManifestMetadata {
    name: String,
    labels: BTreeMap<String, String>,
}

#[derive(Debug, serde::Deserialize)]
struct KubernetesServiceSpec {
    ports: Vec<KubernetesServicePort>,
}

#[derive(Debug, serde::Deserialize)]
struct KubernetesServicePort {
    name: String,
    port: u16,
}

#[derive(Debug, serde::Deserialize)]
struct PrometheusRuleManifest {
    #[serde(rename = "apiVersion")]
    api_version: String,
    kind: String,
    metadata: ManifestMetadata,
    spec: PrometheusRuleSpec,
}

#[derive(Debug, serde::Deserialize)]
struct ServiceMonitorManifest {
    #[serde(rename = "apiVersion")]
    api_version: String,
    kind: String,
    metadata: ManifestMetadata,
    spec: ServiceMonitorSpec,
}

#[derive(Debug, serde::Deserialize)]
struct ServiceMonitorSpec {
    selector: LabelSelector,
    endpoints: Vec<ServiceMonitorEndpoint>,
}

#[derive(Debug, serde::Deserialize)]
struct LabelSelector {
    #[serde(rename = "matchLabels")]
    match_labels: BTreeMap<String, String>,
}

#[derive(Debug, serde::Deserialize)]
struct ServiceMonitorEndpoint {
    port: String,
    path: String,
    interval: String,
    #[serde(rename = "scrapeTimeout")]
    scrape_timeout: String,
}

#[derive(Debug, serde::Deserialize)]
struct PrometheusRuleSpec {
    groups: Vec<PrometheusRuleGroup>,
}

#[derive(Debug, serde::Deserialize)]
struct PrometheusRuleGroup {
    name: String,
    rules: Vec<PrometheusAlertRule>,
}

#[derive(Debug, serde::Deserialize)]
struct PrometheusAlertRule {
    alert: String,
    expr: String,
    annotations: BTreeMap<String, String>,
}

fn parse_prometheus_rules() -> PrometheusRuleManifest {
    serde_yaml::from_str(PROMETHEUS_RULES)
        .expect("cache-service PrometheusRule manifest must parse as YAML")
}

fn parse_service_monitor() -> ServiceMonitorManifest {
    serde_yaml::from_str(SERVICE_MONITOR)
        .expect("cache-service ServiceMonitor manifest must parse as YAML")
}

fn parse_kubernetes_service() -> KubernetesServiceManifest {
    serde_yaml::from_str(KUBERNETES_SERVICE)
        .expect("cache-service Kubernetes Service manifest must parse as YAML")
}

fn parse_grafana_dashboard() -> serde_json::Value {
    serde_json::from_str(GRAFANA_DASHBOARD)
        .expect("cache-service Grafana dashboard must parse as JSON")
}

#[test]
fn snapshot_tracks_object_type_traffic_independently() {
    let metrics = CacheMetrics::stub();

    metrics.record_cache_miss(ObjectType::Metadata);
    metrics.record_origin_fetch(ObjectType::Metadata, 10.0, 7);
    metrics.record_origin_head(ObjectType::Metadata, 4.0);
    metrics.record_bytes_served(ObjectType::Metadata, 7, false);
    metrics.record_cache_hit(ObjectType::Shard);
    metrics.record_bytes_served(ObjectType::Shard, 11, true);
    metrics.record_push_warming(ObjectType::Shard, 11);
    metrics.record_mutable_read_rejection("GET");
    metrics.record_mutable_write_rejection();
    metrics.record_mutable_proxy_get();
    metrics.record_mutable_proxy_head();
    metrics.record_mutable_proxy_bytes(13);
    metrics.record_mutable_proxy_stream_error("GET");

    let stats = metrics.snapshot();
    assert_eq!(stats.cache_misses, 1);
    assert_eq!(stats.cache_hits, 1);
    assert_eq!(stats.origin_fetches, 1);
    assert_eq!(stats.origin_head_requests, 1);
    assert_eq!(stats.by_object_type.metadata.cache_misses, 1);
    assert_eq!(stats.by_object_type.metadata.origin_fetches, 1);
    assert_eq!(stats.by_object_type.metadata.origin_head_requests, 1);
    assert_eq!(stats.by_object_type.metadata.origin_fetch_bytes, 7);
    assert_eq!(stats.by_object_type.metadata.bytes_served_from_origin, 7);
    assert_eq!(stats.by_object_type.shard.cache_hits, 1);
    assert_eq!(stats.by_object_type.shard.origin_avoided_reads, 1);
    assert_eq!(stats.by_object_type.shard.bytes_served_from_cache, 11);
    assert_eq!(stats.by_object_type.shard.push_warming_writes, 1);
    assert_eq!(stats.by_object_type.xorb.cache_hits, 0);
    assert_eq!(stats.mutable_read_rejections, 1);
    assert_eq!(stats.mutable_write_rejections, 1);
    assert_eq!(stats.mutable_proxy_reads, 2);
    assert_eq!(stats.mutable_proxy_gets, 1);
    assert_eq!(stats.mutable_proxy_heads, 1);
    assert_eq!(stats.mutable_proxy_bytes, 13);
    assert_eq!(stats.mutable_proxy_stream_errors, 1);
}

#[test]
fn rendered_core_metrics_match_admin_snapshot_counters() {
    let metrics = CacheMetrics::stub();

    metrics.record_cache_miss(ObjectType::Metadata);
    metrics.record_coalesced_miss(ObjectType::Metadata);
    metrics.record_origin_fetch(ObjectType::Metadata, 10.0, 7);
    metrics.record_origin_head(ObjectType::Metadata, 4.0);
    metrics.record_bytes_served(ObjectType::Metadata, 7, false);
    metrics.record_cache_hit(ObjectType::Shard);
    metrics.record_bytes_served(ObjectType::Shard, 11, true);
    metrics.record_push_warming(ObjectType::Shard, 13);
    metrics.record_dedup_query(5.0, 3, 2);
    metrics.record_mutable_proxy_get();
    metrics.record_mutable_proxy_head();
    metrics.record_mutable_proxy_bytes(17);
    metrics.record_mutable_proxy_stream_error("GET");
    metrics.set_bytes_stored(29);
    metrics.set_inflight_misses(31);
    metrics.set_active_connections(37);

    let stats = metrics.snapshot();
    let rendered = metrics.render();

    assert_eq!(
        sum_prometheus_metric(&rendered, "cache_hit_total"),
        stats.cache_hits as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "origin_avoided_reads_total"),
        stats.origin_avoided_reads as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "cache_miss_total"),
        stats.cache_misses as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "cache_miss_coalesced_total"),
        stats.coalesced_misses as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "origin_fetch_total"),
        stats.origin_fetches as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "origin_fetch_bytes"),
        stats.origin_fetch_bytes as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "origin_head_total"),
        stats.origin_head_requests as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "cache_bytes_served"),
        stats.bytes_served_total as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "push_warming_total"),
        stats.push_warming_writes as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "push_warming_bytes"),
        stats.push_warming_bytes as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "dedup_query_total"),
        stats.dedup_queries as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "dedup_chunks_known"),
        stats.dedup_known_chunks as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "dedup_chunks_unknown"),
        stats.dedup_unknown_chunks as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "mutable_path_proxy_read_total"),
        stats.mutable_proxy_reads as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "mutable_path_proxy_bytes"),
        stats.mutable_proxy_bytes as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "mutable_path_proxy_stream_error_total"),
        stats.mutable_proxy_stream_errors as f64
    );
    assert_eq!(sum_prometheus_metric(&rendered, "cache_bytes_stored"), 29.0);
    assert_eq!(
        sum_prometheus_metric(&rendered, "cache_inflight_misses"),
        stats.inflight_misses as f64
    );
    assert_eq!(
        sum_prometheus_metric(&rendered, "active_connections"),
        stats.active_connections as f64
    );
}

#[test]
fn rendered_eviction_metrics_match_cache_store_snapshot() {
    let metrics = CacheMetrics::stub();
    let eviction_stats = CacheEvictionStats {
        total: 5,
        xorb: 2,
        shard: 1,
        pack: 0,
        pack_index: 1,
        metadata: 1,
    };

    let rendered = metrics.render_with_cache_store(100, 200, &eviction_stats);

    assert_eq!(
        sum_prometheus_metric(&rendered, "cache_eviction_total"),
        5.0
    );
    assert_eq!(sum_prometheus_metric(&rendered, "cache_max_bytes"), 100.0);
    assert_eq!(
        sum_prometheus_metric(&rendered, "cache_max_object_bytes"),
        200.0
    );
    assert!(rendered.contains(r#"cache_eviction_total{object_type="xorb"} 2"#));
    assert!(rendered.contains(r#"cache_eviction_total{object_type="pack_index"} 1"#));
    assert!(rendered.contains(r#"cache_eviction_total{object_type="metadata"} 1"#));
}

#[test]
fn render_includes_integrity_repair_counter() {
    let Ok(metrics) = CacheMetrics::new() else {
        return;
    };

    record_cache_integrity_repairs("runtime", "missing_files_repaired", 1);

    let body = metrics.render();
    assert!(body.contains("cache_integrity_repair_total"));
    assert!(body.contains(r#"phase="runtime""#));
    assert!(body.contains(r#"event="missing_files_repaired""#));
}

#[test]
fn monitoring_docs_include_cache_service_alert_rules() {
    let manifest = parse_prometheus_rules();
    assert_eq!(manifest.api_version, "monitoring.coreos.com/v1");
    assert_eq!(manifest.kind, "PrometheusRule");
    assert_eq!(manifest.metadata.name, "crab-cache-server");
    assert_eq!(
        manifest.metadata.labels.get("app").map(String::as_str),
        Some("crab-cache-server")
    );

    let group = manifest
        .spec
        .groups
        .iter()
        .find(|group| group.name == "crab-cache.rules")
        .expect("cache-service PrometheusRule must define crab-cache.rules");

    for (alert, runbook_anchor) in [
        (
            "CrabCacheRuntimeIntegrityRepair",
            "#crab-cache-runtime-integrity-repair",
        ),
        (
            "CrabCacheStartupIntegrityRepair",
            "#crab-cache-startup-integrity-repair",
        ),
        (
            "CrabCacheOriginFallbackHigh",
            "#crab-cache-origin-fallback-high",
        ),
        ("CrabCacheHitRateLow", "#crab-cache-hit-rate-low"),
        ("CrabCacheEvictionPressure", "#crab-cache-eviction-pressure"),
        (
            "CrabCacheMutableProxyActive",
            "#crab-cache-mutable-proxy-active",
        ),
    ] {
        let rule = group
            .rules
            .iter()
            .find(|rule| rule.alert == alert)
            .unwrap_or_else(|| panic!("PrometheusRule manifest missing alert rule {alert}"));
        assert!(
            !rule.expr.trim().is_empty(),
            "PrometheusRule manifest missing alert rule {alert}"
        );
        let expected_runbook_url =
            format!("https://crab.build/docs/cli/cache-service/runbooks{runbook_anchor}");
        assert_eq!(
            rule.annotations.get("runbook_url").map(String::as_str),
            Some(expected_runbook_url.as_str()),
            "PrometheusRule manifest missing runbook_url for {alert}"
        );
        assert!(
            MONITORING_DOCS.contains(alert),
            "monitoring docs missing alert rule {alert}"
        );
        assert!(
            RUNBOOK_DOCS.contains(alert),
            "runbook docs missing alert rule {alert}"
        );
        assert!(
            RUNBOOK_DOCS.contains(runbook_anchor.trim_start_matches('#')),
            "runbook docs missing stable anchor for {alert}"
        );
    }

    for metric in [
        "cache_integrity_repair_total",
        "cache_eviction_total",
        "cache_max_bytes",
        "origin_fetch_total",
        "cache_hit_total",
        "cache_miss_total",
        "mutable_path_proxy_read_total",
        "origin_avoided_reads_total",
    ] {
        assert!(
            PROMETHEUS_RULES.contains(metric),
            "PrometheusRule manifest missing metric {metric}"
        );
        assert!(
            MONITORING_DOCS.contains(metric),
            "monitoring docs missing metric {metric}"
        );
    }

    assert!(MONITORING_DOCS.contains("crab/deploy/cache-service/kubernetes/prometheus-rules.yaml"));
    assert!(MONITORING_DOCS.contains("runbook_url"));
    assert!(MONITORING_DOCS.contains("/docs/cli/cache-service/runbooks"));
}

#[test]
fn service_monitor_scrapes_cache_service_metrics_endpoint() {
    let service = parse_kubernetes_service();
    assert_eq!(service.api_version, "v1");
    assert_eq!(service.kind, "Service");
    assert_eq!(service.metadata.name, "crab-cache-server");

    let monitor = parse_service_monitor();
    assert_eq!(monitor.api_version, "monitoring.coreos.com/v1");
    assert_eq!(monitor.kind, "ServiceMonitor");
    assert_eq!(monitor.metadata.name, service.metadata.name);
    assert_eq!(
        monitor.metadata.labels.get("app").map(String::as_str),
        Some("crab-cache-server")
    );
    assert_eq!(
        monitor.spec.selector.match_labels.get("app"),
        service.metadata.labels.get("app")
    );

    let endpoint = monitor
        .spec
        .endpoints
        .first()
        .expect("cache-service ServiceMonitor must define an endpoint");
    let service_port = service
        .spec
        .ports
        .iter()
        .find(|port| port.name == endpoint.port)
        .expect("ServiceMonitor endpoint port must match a Service port name");

    assert_eq!(service_port.port, 8443);
    assert_eq!(endpoint.path, "/v1/metrics");
    assert_eq!(endpoint.interval, "30s");
    assert_eq!(endpoint.scrape_timeout, "10s");
    assert!(MONITORING_DOCS.contains("/v1/metrics"));
    assert!(MONITORING_DOCS.contains("crab/deploy/cache-service/kubernetes/service-monitor.yaml"));
}

#[test]
fn grafana_dashboard_queries_exported_cache_service_metrics() {
    let dashboard = parse_grafana_dashboard();
    assert_eq!(dashboard["uid"], "crab-cache-service");
    assert_eq!(dashboard["title"], "Crab Cache Service");

    let variables = dashboard["templating"]["list"]
        .as_array()
        .expect("dashboard templating list must be an array");
    assert!(variables.iter().any(|variable| {
        variable["name"] == "DS_PROMETHEUS" && variable["type"] == "datasource"
    }));

    let panels = dashboard["panels"]
        .as_array()
        .expect("dashboard panels must be an array");
    assert!(
        panels.len() >= 8,
        "dashboard should cover core cache-service signals"
    );

    let exported_metrics = [
        "active_connections",
        "cache_bytes_served",
        "cache_bytes_stored",
        "cache_eviction_total",
        "cache_hit_total",
        "cache_inflight_misses",
        "cache_integrity_repair_total",
        "cache_max_bytes",
        "cache_max_object_bytes",
        "cache_miss_total",
        "dedup_chunks_known",
        "dedup_chunks_unknown",
        "dedup_query_total",
        "mutable_path_proxy_read_total",
        "mutable_path_proxy_stream_error_total",
        "origin_avoided_reads_total",
        "origin_fetch_bytes",
        "origin_fetch_total",
        "push_warming_total",
    ];

    let mut expressions = Vec::new();
    for panel in panels {
        assert!(
            panel["title"]
                .as_str()
                .is_some_and(|title| !title.is_empty()),
            "dashboard panel is missing a title"
        );
        let targets = panel["targets"]
            .as_array()
            .expect("dashboard panel targets must be an array");
        assert!(
            !targets.is_empty(),
            "dashboard panel must include at least one query target"
        );
        for target in targets {
            let expr = target["expr"]
                .as_str()
                .expect("dashboard target must define a PromQL expression");
            assert!(
                exported_metrics.iter().any(|metric| expr.contains(metric)),
                "dashboard query references no exported cache-service metric: {expr}"
            );
            expressions.push(expr);
        }
    }

    let dashboard_queries = expressions.join("\n");
    for metric in exported_metrics {
        assert!(
            dashboard_queries.contains(metric),
            "dashboard missing exported metric {metric}"
        );
        assert!(
            MONITORING_DOCS.contains(metric),
            "monitoring docs missing dashboard metric {metric}"
        );
    }
    assert!(MONITORING_DOCS.contains("crab/deploy/cache-service/grafana-dashboard.json"));
}

fn sum_prometheus_metric(body: &str, name: &str) -> f64 {
    body.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let mut fields = line.split_whitespace();
            let series = fields.next()?;
            let metric = series.split_once('{').map_or(series, |(metric, _)| metric);
            if metric != name {
                return None;
            }
            fields.next()?.parse::<f64>().ok()
        })
        .sum()
}
