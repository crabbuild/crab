use super::*;
use crate::cost::inventory::{ClassStats, InventorySourceInfo, PrefixStats};
use crate::cost::pricing::override_file::{ResolvedPriceSchedule, ResolvedTable};
use std::collections::BTreeMap;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).expect("valid decimal")
}

fn make_price_table() -> ResolvedTable {
    let mut entries = BTreeMap::new();
    entries.insert(
        (
            "aws".to_string(),
            "us-east-1".to_string(),
            "Standard".to_string(),
        ),
        ResolvedPriceSchedule {
            gb_month_usd: dec("0.023"),
            put_per_k_ops_usd: dec("0.005"),
            get_per_k_ops_usd: dec("0.0004"),
            list_per_k_ops_usd: dec("0.005"),
            head_per_k_ops_usd: dec("0.0004"),
            retrieval_per_gb_usd: dec("0.0"),
            min_retention_days: 0,
            min_object_size_bytes: 0,
            egress_per_gb_usd: dec("0.09"),
        },
    );
    entries.insert(
        (
            "aws".to_string(),
            "us-east-1".to_string(),
            "Standard-IA".to_string(),
        ),
        ResolvedPriceSchedule {
            gb_month_usd: dec("0.0125"),
            put_per_k_ops_usd: dec("0.01"),
            get_per_k_ops_usd: dec("0.001"),
            list_per_k_ops_usd: dec("0.005"),
            head_per_k_ops_usd: dec("0.001"),
            retrieval_per_gb_usd: dec("0.01"),
            min_retention_days: 30,
            min_object_size_bytes: 128_000,
            egress_per_gb_usd: dec("0.09"),
        },
    );
    ResolvedTable {
        embedded_version: "2026-03-01".to_string(),
        override_version: None,
        entries,
    }
}

fn make_inventory(standard_bytes: u64, ia_bytes: u64) -> Inventory {
    let mut per_class = BTreeMap::new();
    if standard_bytes > 0 {
        per_class.insert(
            "S3 Standard".to_string(),
            ClassStats {
                objects: standard_bytes / 1_000_000,
                bytes: standard_bytes,
            },
        );
    }
    if ia_bytes > 0 {
        per_class.insert(
            "S3 Standard-IA".to_string(),
            ClassStats {
                objects: ia_bytes / 1_000_000,
                bytes: ia_bytes,
            },
        );
    }

    let mut per_prefix = BTreeMap::new();
    per_prefix.insert(
        ".crab/xorbs/".to_string(),
        PrefixStats {
            objects: (standard_bytes + ia_bytes) / 1_000_000,
            bytes: standard_bytes + ia_bytes,
        },
    );

    Inventory {
        source: InventorySourceInfo::Live {
            list_concurrency: 32,
            sample_ratio: None,
        },
        scanned_at: "2026-03-01T00:00:00Z".to_string(),
        total_objects: (standard_bytes + ia_bytes) / 1_000_000,
        total_bytes: standard_bytes + ia_bytes,
        per_class,
        per_prefix,
        heaviest_cold: Vec::new(),
    }
}

#[test]
fn ia_rule_fires_when_savings_above_threshold() {
    let inventory = make_inventory(100 * 1024 * 1024 * 1024, 0); // 100 GiB Standard
    let price_table = make_price_table();
    let ctx = RuleContext {
        inventory: &inventory,
        price_table: &price_table,
        provider: "aws".to_string(),
        region: "us-east-1".to_string(),
        applied_rules: &[],
    };

    let rule = rule_apply_tier_plan_ia();
    let rec = (rule.evaluate)(&ctx);
    assert!(rec.is_some());
    let rec = rec.expect("recommendation");
    assert!(rec.delta_usd_month > Decimal::ONE);
    assert_eq!(rec.risk_level, RiskLevel::Low);
}

#[test]
fn ia_rule_does_not_fire_when_no_standard_bytes() {
    let inventory = make_inventory(0, 100 * 1024 * 1024 * 1024);
    let price_table = make_price_table();
    let ctx = RuleContext {
        inventory: &inventory,
        price_table: &price_table,
        provider: "aws".to_string(),
        region: "us-east-1".to_string(),
        applied_rules: &[],
    };

    let rule = rule_apply_tier_plan_ia();
    let rec = (rule.evaluate)(&ctx);
    assert!(rec.is_none());
}

#[test]
fn ruleset_builtin_has_five_rules() {
    let ruleset = RuleSet::builtin();
    assert_eq!(ruleset.rules.len(), 5);
}

#[test]
fn ruleset_empty_produces_no_recommendations() {
    let inventory = make_inventory(0, 0);
    let price_table = make_price_table();
    let ctx = RuleContext {
        inventory: &inventory,
        price_table: &price_table,
        provider: "aws".to_string(),
        region: "us-east-1".to_string(),
        applied_rules: &[],
    };

    let ruleset = RuleSet::empty();
    let recs = ruleset.run(&ctx);
    assert!(recs.is_empty());
}

#[test]
fn dependency_graph_disabled_recs_display_but_dont_fire() {
    let inventory = make_inventory(0, 100 * 1024 * 1024 * 1024);
    let mut price_table = make_price_table();
    // Add Glacier pricing.
    price_table.entries.insert(
        (
            "aws".to_string(),
            "us-east-1".to_string(),
            "Glacier".to_string(),
        ),
        ResolvedPriceSchedule {
            gb_month_usd: dec("0.004"),
            put_per_k_ops_usd: dec("0.03"),
            get_per_k_ops_usd: dec("0.01"),
            list_per_k_ops_usd: dec("0.005"),
            head_per_k_ops_usd: dec("0.01"),
            retrieval_per_gb_usd: dec("0.03"),
            min_retention_days: 90,
            min_object_size_bytes: 40_960,
            egress_per_gb_usd: dec("0.09"),
        },
    );

    let ctx = RuleContext {
        inventory: &inventory,
        price_table: &price_table,
        provider: "aws".to_string(),
        region: "us-east-1".to_string(),
        applied_rules: &[], // IA not applied
    };

    let ruleset = RuleSet::builtin();
    let recs = ruleset.run(&ctx);

    // Glacier rule depends on IA rule. Since IA is not applied,
    // the Glacier recommendation should be disabled.
    for rec in &recs {
        if rec.title.contains("Glacier") {
            assert!(
                !rec.enabled,
                "Glacier rec should be disabled when IA not applied"
            );
        }
    }
}

#[test]
fn risk_level_display() {
    assert_eq!(format!("{}", RiskLevel::Low), "low");
    assert_eq!(format!("{}", RiskLevel::Medium), "medium");
    assert_eq!(format!("{}", RiskLevel::High), "high");
}
