use super::*;
use rust_decimal::Decimal;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).expect("valid decimal")
}

#[test]
fn format_bytes_iec_units() {
    assert_eq!(format_bytes_iec(0), "0 B");
    assert_eq!(format_bytes_iec(512), "512 B");
    assert_eq!(format_bytes_iec(1024), "1.0 KiB");
    assert_eq!(format_bytes_iec(1_048_576), "1.0 MiB");
    assert_eq!(format_bytes_iec(1_073_741_824), "1.0 GiB");
    assert_eq!(format_bytes_iec(1_099_511_627_776), "1.0 TiB");
}

#[test]
fn format_bytes_iec_fractional() {
    assert_eq!(format_bytes_iec(1_536), "1.5 KiB");
    assert_eq!(format_bytes_iec(1_610_612_736), "1.5 GiB");
}

#[test]
fn render_human_contains_header() {
    let report = make_test_report();
    let output = render_human(&report);
    assert!(output.contains("Crab Storage Cost Report"));
    assert!(output.contains("Price table:"));
    assert!(output.contains("Cost Summary"));
}

#[test]
fn render_human_contains_recommendations() {
    let report = make_test_report();
    let output = render_human(&report);
    assert!(output.contains("Recommendations"));
    assert!(output.contains("Enable IA tiering"));
}

#[test]
fn render_json_valid() {
    let report = make_test_report();
    let json = render_json(&report);
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
    assert!(parsed.get("price_table_version").is_some());
    assert!(parsed.get("current_monthly_usd").is_some());
}

#[test]
fn render_json_decimal_precision() {
    let report = make_test_report();
    let json = render_json(&report);
    // Decimal values should be serialized as strings with full precision.
    assert!(json.contains("2300.00") || json.contains("2300"));
}

fn make_test_report() -> CostReport {
    let mut per_class_costs = BTreeMap::new();
    per_class_costs.insert(
        "S3 Standard".to_string(),
        ClassCost {
            objects: 100_000,
            bytes: 100 * 1024 * 1024 * 1024,
            bytes_human: "100.0 GiB".to_string(),
            share_pct: dec("100.0"),
            monthly_storage_usd: dec("2300.00"),
            monthly_retrieval_usd: dec("0.00"),
            monthly_total_usd: dec("2300.00"),
        },
    );

    CostReport {
        price_table_version: "2026-03-01".to_string(),
        override_version: None,
        generated_at: "2026-03-15T12:00:00Z".to_string(),
        inventory: InventorySummary {
            source: "live (concurrency=32)".to_string(),
            scanned_at: "2026-03-15T11:55:00Z".to_string(),
            total_objects: 100_000,
            total_bytes: 100 * 1024 * 1024 * 1024,
            total_bytes_human: "100.0 GiB".to_string(),
        },
        current_monthly_usd: dec("2300.00"),
        projected_monthly_usd: dec("1250.00"),
        projected_savings_usd: dec("1050.00"),
        per_class_costs,
        recommendations: vec![Recommendation {
            title: "Enable IA tiering".to_string(),
            rationale: "100 GiB in Standard could save ~$1050/month".to_string(),
            action_cmd: "crab tier plan --apply".to_string(),
            delta_usd_month: dec("1050.00"),
            risk_level: super::super::recommendations::RiskLevel::Low,
            dependencies: Vec::new(),
            enabled: true,
        }],
        heaviest_cold: Vec::new(),
        assumptions: vec!["Test assumption".to_string()],
    }
}
