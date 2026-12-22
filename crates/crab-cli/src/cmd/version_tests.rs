use super::*;

#[test]
fn version_payload_populates_required_fields() {
    let payload = VersionPayload {
        crab_version: env!("CRAB_BUILD_VERSION").to_owned(),
        git_sha: env!("CRAB_BUILD_GIT_SHA").to_owned(),
        build_timestamp: env!("CRAB_BUILD_TIMESTAMP").to_owned(),
        schemas: schema_registry(),
    };
    assert!(!payload.crab_version.is_empty());
    assert!(!payload.git_sha.is_empty());
    assert!(!payload.build_timestamp.is_empty());
    assert!(!payload.schemas.is_empty());
}

#[test]
fn schema_registry_has_version_entry() {
    let schemas = schema_registry();
    assert_eq!(schemas.get("version").map(String::as_str), Some("1.0"));
}

#[test]
fn schema_registry_keys_are_sorted() {
    let schemas = schema_registry();
    let keys: Vec<&String> = schemas.keys().collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "BTreeMap keys should be in sorted order");
}

#[test]
fn schema_registry_is_comprehensive() {
    let schemas = schema_registry();

    // Migrated commands at v1.1
    for name in [
        "diff",
        "du",
        "lfs.locks",
        "lfs.status",
        "lock",
        "locks",
        "ls-files",
        "unlock",
    ] {
        assert_eq!(
            schemas.get(name).map(String::as_str),
            Some("1.1"),
            "missing or wrong version for {name}"
        );
    }

    // New --json commands at v1.0
    for name in [
        "config.get",
        "cost",
        "daemon.list",
        "daemon.status",
        "doctor",
        "env",
        "errors",
        "mirror.apply",
        "mirror.check",
        "optimize.apply",
        "optimize.plan",
        "staging.stats",
        "stat",
        "stat.classes",
        "stat.perf",
        "stat.push-plan",
        "server.auth.login",
        "server.auth.logout",
        "server.auth.status",
        "skills.install",
        "skills.list",
        "status",
        "tier.plan",
        "track",
        "version",
        "workflow.results",
        "replica.certification",
        "replica.evidence.verify",
        "replica.live-control-plane.evidence",
        "replica.live-smoke.evidence",
    ] {
        assert_eq!(
            schemas.get(name).map(String::as_str),
            Some("1.0"),
            "missing or wrong version for {name}"
        );
    }

    // Streaming commands at v1.0
    for name in [
        "add",
        "clone",
        "dehydrate",
        "export.summary",
        "fetch",
        "fsck",
        "gc",
        "hydrate",
        "optimize.xorbs.plan",
        "prune",
        "push",
        "repack",
    ] {
        assert_eq!(
            schemas.get(name).map(String::as_str),
            Some("1.0"),
            "missing or wrong version for {name}"
        );
    }

    // Event schemas at v1.0
    for name in [
        "add.event",
        "clone.event",
        "dehydrate.event",
        "export.file",
        "export.plan",
        "fetch.event",
        "fsck.event",
        "gc.event",
        "hydrate.event",
        "mirror.apply.event",
        "mirror.check.event",
        "optimize.xorbs.event",
        "prune.event",
        "push.event",
        "repack.event",
        "tier.event",
    ] {
        assert_eq!(
            schemas.get(name).map(String::as_str),
            Some("1.0"),
            "missing or wrong version for {name}"
        );
    }

    // Error schema at v1.0
    assert_eq!(
        schemas.get("error").map(String::as_str),
        Some("1.0"),
        "missing error schema"
    );

    // Total count: 8 migrated + 30 new json + 12 streaming + 16 events + 1 error = 67
    assert_eq!(schemas.len(), 67, "unexpected schema count");
}

#[test]
fn version_text_mode_succeeds() {
    let result = run_version(OutputMode::Text);
    assert!(result.is_ok());
}

#[test]
fn version_json_mode_succeeds() {
    let result = run_version(OutputMode::Json);
    assert!(result.is_ok());
}
