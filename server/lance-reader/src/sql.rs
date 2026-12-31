use super::{Result, policy};
use datafusion::{
    common::tree_node::TreeNode,
    execution::{
        SessionStateBuilder,
        disk_manager::{DiskManagerBuilder, DiskManagerMode},
        runtime_env::RuntimeEnvBuilder,
    },
    logical_expr::LogicalPlan,
    prelude::{SessionConfig, SessionContext},
};
use std::sync::Arc;

pub(super) async fn query(dataset: lance::Dataset, sql: &str) -> Result<Vec<u8>> {
    let runtime = RuntimeEnvBuilder::new()
        .with_memory_limit(128 << 20, 1.0)
        .with_disk_manager_builder(
            DiskManagerBuilder::default().with_mode(DiskManagerMode::Disabled),
        )
        .build_arc()?;
    // Table functions could open independent files at planning time.
    let state = SessionStateBuilder::new()
        .with_default_features()
        .with_table_functions(Default::default())
        .with_runtime_env(runtime)
        .with_config(
            SessionConfig::new()
                .with_target_partitions(1)
                .with_batch_size(1024),
        )
        .build();
    let ctx = SessionContext::new_with_state(state);
    ctx.register_table("data", Arc::new(dataset))?;
    let plan = policy::logical(&ctx, sql, &["data".to_owned()], true).await?;
    // This worker admits one bounded source. It cannot partition a join.
    if plan.exists(|node| Ok(matches!(node, LogicalPlan::Join(_))))? {
        return Err("joins are unavailable for Lance".into());
    }
    let stream = ctx
        .execute_logical_plan(policy::widen_aggregates(plan, true)?)
        .await?
        .execute_stream()
        .await?;
    policy::dataset_rows(stream, 10_000).await
}
