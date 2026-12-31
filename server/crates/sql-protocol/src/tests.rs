use super::*;

#[test]
fn ordered_merge_carries_large_runs_without_rewriting_them() {
    for width in 2..=MAX_SLOTS {
        let rewrite = intermediate_runs(width);
        let final_width = |n: usize| width - n + n.div_ceil(MERGE_FAN_IN);
        assert!(final_width(rewrite) <= MERGE_FAN_IN);
        assert!(rewrite == 0 || final_width(rewrite - 1) > MERGE_FAN_IN);
        assert_ne!(rewrite % MERGE_FAN_IN, 1);
    }
}

#[test]
fn independent_work_excludes_exchanges_even_with_a_partial_result() {
    let mut plan = ScanPlan::default();
    assert!(!plan.independent());
    plan.averages.push(0);
    assert!(plan.independent());
    plan.exchange = Some("key".into());
    assert!(!plan.independent());
}

#[test]
fn grouped_join_requires_both_inputs_to_project_the_same_key() {
    let plan = |key| ScanPlan {
        grouped_key: key,
        ..ScanPlan::default()
    };
    assert_eq!(
        ScanPlan::join_group(&[plan(Some(2)), plan(Some(2))]),
        Some(2)
    );
    assert_eq!(ScanPlan::join_group(&[plan(Some(2)), plan(Some(1))]), None);
    assert_eq!(ScanPlan::join_group(&[plan(None), plan(Some(2))]), None);
    assert_eq!(ScanPlan::join_group(&[plan(Some(2))]), None);
}
