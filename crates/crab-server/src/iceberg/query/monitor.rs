use std::io::Cursor;

use arrow_array::{Array, Int64Array};
use arrow_ipc::reader::StreamReader;
use uuid::Uuid;

use super::{Catalog, Options, Request, Source, submit};
use crate::cells::repository::iceberg_controls::{IcebergCheck, IcebergRule};

fn counts(bytes: &[u8], unique: bool) -> Option<[u64; 3]> {
    let mut batches = StreamReader::try_new(Cursor::new(bytes), None).ok()?;
    let batch = batches.next()?.ok()?;
    if batch.num_rows() != 1
        || batch.num_columns() != 2 + usize::from(unique)
        || batches.next().is_some()
    {
        return None;
    }
    let count = |i| {
        let column = batch.column(i).as_any().downcast_ref::<Int64Array>()?;
        if column.is_null(0) {
            return None;
        }
        u64::try_from(column.value(0)).ok()
    };
    let present = count(1)?;
    let distinct = if unique { count(2)? } else { present };
    let values = [count(0)?, present, distinct];
    (values[0] >= values[1] && values[1] >= values[2]).then_some(values)
}

fn assess(rule: &IcebergRule, check: &mut IcebergCheck, [total, present, distinct]: [u64; 3]) {
    let nulls = total - present;
    check.rows = Some(total.to_string());
    check.nulls = Some(nulls.to_string());
    if total < rule.min_rows {
        check
            .alerts
            .push(format!("{total} rows, minimum {}", rule.min_rows));
    }
    if total == 0 {
        check.alerts.push("No rows to assess the null rate".into());
    } else if (nulls as f64) * 100.0 > rule.max_null_percent * total as f64 {
        check.alerts.push(format!(
            "{} has {nulls} nulls, above {}%",
            rule.column, rule.max_null_percent
        ));
    }
    if rule.unique {
        let duplicates = present - distinct;
        check.duplicates = Some(duplicates.to_string());
        if duplicates > 0 {
            check.alerts.push(format!(
                "{} has {duplicates} repeated non-null values",
                rule.column
            ));
        }
    }
}

pub(in crate::iceberg) async fn execute(
    catalog: Catalog,
    rev: String,
    rule: &IcebergRule,
    check: &mut IcebergCheck,
) -> Result<(), &'static str> {
    let repo = &catalog.repository.config;
    let column = rule.column.replace('"', "\"\"");
    // A constant placeholder alongside aggregates is outside the worker's SQL subset.
    let distinct = if rule.unique {
        format!(", COUNT(DISTINCT \"{column}\") AS distinct_values")
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT COUNT(*) AS total_rows, COUNT(\"{column}\") AS present_rows{distinct} FROM data"
    );
    let source = Source {
        alias: "data".into(),
        namespace: rule.namespace.split('.').map(str::to_owned).collect(),
        table: rule.table.clone(),
        snapshot: None,
    };
    let request = Request {
        background: false,
        request_id: Uuid::now_v7(),
        rev,
        inputs: vec![source],
        sql,
    };
    let response = submit(
        catalog.server,
        catalog.principal,
        (repo.owner.clone(), repo.name.clone()),
        request,
        None,
        Options::default(),
    )
    .await
    .map_err(|error| match error {
        super::CatalogError::Worker(super::WorkerFailure::UnsupportedSql) => {
            "The check no longer matches a supported column. Refresh the branch in Settings and review the column name and type."
        }
        _ => "SQL check failed. Review the column, query history and compute limits.",
    })?;
    let invalid = "The SQL check returned no valid counts.";
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .map_err(|_| invalid)?;
    assess(rule, check, counts(&bytes, rule.unique).ok_or(invalid)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_include_the_threshold_and_treat_an_empty_null_rate_as_unknown() {
        let rule = IcebergRule {
            reference: "refs/heads/main".into(),
            namespace: "sales".into(),
            table: "orders".into(),
            column: "id".into(),
            min_rows: 4,
            max_null_percent: 25.,
            unique: true,
            hours: 24,
        };
        for (values, alerts) in [
            ([4, 3, 3], 0),
            ([4, 3, 2], 1),
            ([4, 2, 2], 1),
            ([3, 3, 3], 1),
            ([0, 0, 0], 2),
        ] {
            let mut check = IcebergCheck::default();
            assess(&rule, &mut check, values);
            assert_eq!(check.alerts.len(), alerts, "{values:?}");
        }
    }
}
