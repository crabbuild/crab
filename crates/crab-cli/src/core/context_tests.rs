use super::*;

#[test]
fn default_context_has_perf_enabled() {
    let ctx = AppContext::default();
    assert!(ctx.perf().enabled);
}

#[test]
fn clone_shares_same_arc() {
    let ctx = AppContext::default();
    let ctx2 = ctx.clone();
    assert!(std::ptr::eq(ctx.perf(), ctx2.perf()));
}

#[test]
fn custom_perf_config_propagates() {
    let config = Config {
        perf: EngineConfig {
            enabled: true,
            shard_bloom: false,
            ..EngineConfig::default()
        },
        ..Config::default()
    };
    let ctx = AppContext::new(config, CancellationToken::new());
    assert!(!ctx.perf().shard_bloom_active());
    assert!(ctx.perf().compress_staging_active());
}

#[test]
fn config_accessible_through_context() {
    let config = Config {
        upload_concurrency: 32,
        ..Config::default()
    };
    let ctx = AppContext::new(config, CancellationToken::new());
    assert_eq!(ctx.config().upload_concurrency, 32);
    // perf() is a shorthand for config().perf
    assert!(std::ptr::eq(ctx.perf(), &ctx.config().perf));
}

#[test]
fn cancel_token_clones_from_context() {
    let token = CancellationToken::new();
    let ctx = AppContext::new(Config::default(), token.clone());

    let child = ctx.cancel_token();
    assert!(!child.is_cancelled());

    token.cancel();
    assert!(child.is_cancelled());
}

#[test]
fn metrics_accessible_through_context() {
    let ctx = AppContext::default();
    ctx.metrics().inc_shard_bloom_queries();
    ctx.metrics().inc_shard_bloom_queries();
    assert_eq!(ctx.metrics().snapshot().shard_bloom_queries, 2);
}

#[test]
fn cloned_contexts_share_metrics() {
    let ctx = AppContext::default();
    let ctx2 = ctx.clone();
    ctx.metrics().inc_chunk_index_persistent_hits();
    assert_eq!(ctx2.metrics().snapshot().chunk_index_persistent_hits, 1);
}

#[test]
fn check_cancelled_returns_ok_when_not_cancelled() {
    let ctx = AppContext::default();
    assert!(ctx.check_cancelled().is_ok());
}

#[test]
fn check_cancelled_returns_err_when_cancelled() {
    let token = CancellationToken::new();
    let ctx = AppContext::new(Config::default(), token.clone());
    token.cancel();
    let err = ctx.check_cancelled().unwrap_err();
    assert!(matches!(err, CrabError::Cancelled));
}
