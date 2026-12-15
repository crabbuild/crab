use super::*;

#[test]
fn inventory_source_from_str_auto() {
    assert_eq!(
        "auto".parse::<InventorySource>().unwrap(),
        InventorySource::Auto
    );
    assert_eq!(
        "AUTO".parse::<InventorySource>().unwrap(),
        InventorySource::Auto
    );
    assert_eq!(
        "".parse::<InventorySource>().unwrap(),
        InventorySource::Auto
    );
    assert_eq!(
        "unknown".parse::<InventorySource>().unwrap(),
        InventorySource::Auto
    );
}

#[test]
fn inventory_source_from_str_live() {
    assert_eq!(
        "live".parse::<InventorySource>().unwrap(),
        InventorySource::Live
    );
    assert_eq!(
        "LIVE".parse::<InventorySource>().unwrap(),
        InventorySource::Live
    );
}

#[test]
fn inventory_source_from_str_report() {
    assert_eq!(
        "report".parse::<InventorySource>().unwrap(),
        InventorySource::Report
    );
    assert_eq!(
        "REPORT".parse::<InventorySource>().unwrap(),
        InventorySource::Report
    );
}

#[test]
fn resolve_source_auto_prefers_fresh_report() {
    let result = resolve_source(&InventorySource::Auto, true, Some(24), 48);
    assert_eq!(result, InventorySource::Report);
}

#[test]
fn resolve_source_auto_falls_back_to_live_when_stale() {
    let result = resolve_source(&InventorySource::Auto, true, Some(72), 48);
    assert_eq!(result, InventorySource::Live);
}

#[test]
fn resolve_source_auto_falls_back_to_live_when_no_report() {
    let result = resolve_source(&InventorySource::Auto, false, None, 48);
    assert_eq!(result, InventorySource::Live);
}

#[test]
fn resolve_source_explicit_live_ignores_report() {
    let result = resolve_source(&InventorySource::Live, true, Some(1), 48);
    assert_eq!(result, InventorySource::Live);
}

#[test]
fn resolve_source_explicit_report() {
    let result = resolve_source(&InventorySource::Report, false, None, 48);
    assert_eq!(result, InventorySource::Report);
}

#[test]
fn all_crab_prefixes_covers_required_paths() {
    // C1.6: all Crab prefixes, not only tier-eligible.
    assert!(ALL_CRAB_PREFIXES.contains(&".crab/xorbs/"));
    assert!(ALL_CRAB_PREFIXES.contains(&".crab/shards/"));
    assert!(ALL_CRAB_PREFIXES.contains(&".crab/file-index/"));
}

#[test]
fn resolve_source_auto_at_boundary() {
    // Exactly at max staleness should still be fresh.
    let result = resolve_source(&InventorySource::Auto, true, Some(48), 48);
    assert_eq!(result, InventorySource::Report);
}
