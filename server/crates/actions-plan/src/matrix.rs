use super::{Check, Fields, Value, fields, scalar};

/// Expands a strategy after its expressions have been evaluated.
pub fn expand(strategy: Option<&Value>) -> Check<Vec<Fields>> {
    let Some(strategy) = strategy else {
        return Ok(vec![Fields::new()]);
    };
    let strategy = fields(strategy, &["matrix", "fail-fast", "max-parallel"])?;
    if strategy.get("fail-fast").is_some_and(|v| !v.is_boolean())
        || strategy
            .get("max-parallel")
            .is_some_and(|v| !matches!(v.as_u64(), Some(1..=32)))
    {
        return Err("invalid matrix scheduling limits");
    }
    let Some(matrix) = strategy.get("matrix") else {
        return Ok(vec![Fields::new()]);
    };
    let matrix = matrix.as_object().ok_or("expected a static matrix")?;
    let mut rows = vec![Fields::new()];
    let mut axes: Vec<&String> = Vec::new();
    for (name, values) in matrix {
        if matches!(name.as_str(), "include" | "exclude") {
            continue;
        }
        let values = values.as_array().ok_or("expected matrix values")?;
        if !super::identifier(name)
            || axes.iter().any(|axis| axis.eq_ignore_ascii_case(name))
            || values.is_empty()
            || !values.iter().all(scalar)
            || rows.len() * values.len() > 32
        {
            return Err("invalid or oversized matrix");
        }
        axes.push(name);
        let mut next = Vec::new();
        for row in rows {
            for value in values {
                let mut item = row.clone();
                item.insert(name.clone(), value.clone());
                next.push(item);
            }
        }
        rows = next;
    }
    if axes.is_empty() {
        rows.clear()
    }
    let mut extra = Vec::new();
    // Includes can replace earlier additions but cannot modify an original
    // axis or extend another standalone include.
    for key in ["exclude", "include"] {
        let Some(list) = matrix.get(key) else {
            continue;
        };
        let list = list.as_array().ok_or("invalid matrix adjustments")?;
        if list.len() > 32 {
            return Err("too many matrix adjustments");
        }
        for item in list {
            let item = item.as_object().ok_or("invalid matrix adjustment")?;
            if item.is_empty()
                || !item.values().all(scalar)
                || !item.keys().all(|key| super::identifier(key))
            {
                return Err("invalid matrix value");
            }
            if key == "exclude" {
                if item.keys().any(|k| !axes.contains(&k)) {
                    return Err("unknown matrix axis");
                }
                rows.retain(|row| !item.iter().all(|(k, v)| row.get(k) == Some(v)));
                continue;
            }
            let mut merged = false;
            for row in &mut rows {
                if axes
                    .iter()
                    .all(|k| item.get(*k).is_none_or(|v| row.get(*k) == Some(v)))
                {
                    row.extend(item.clone());
                    merged = true;
                }
            }
            if !merged {
                extra.push(item.clone())
            }
        }
    }
    rows.extend(extra);
    if rows.is_empty() || rows.len() > 32 {
        return Err("empty or oversized matrix");
    }
    // A property that only some legs declare is empty in the others. One that
    // no leg declares stays unknown, so that a typo cannot pass.
    let mut declared = std::collections::BTreeMap::new();
    for row in &rows {
        declared.extend(
            row.keys()
                .map(|key| (key.to_ascii_lowercase(), key.clone())),
        );
    }
    for row in &mut rows {
        let mut absent = declared.clone();
        for key in row.keys() {
            // Separate include entries can still merge into one ambiguous row.
            if absent.remove(&key.to_ascii_lowercase()).is_none() {
                return Err("duplicate matrix property");
            }
        }
        row.extend(absent.into_values().map(|key| (key, Value::Null)));
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn excludes_before_including_and_keeps_standalone_rows_separate() {
        let strategy = json!({"matrix": {
            "os": ["linux", "mac"], "exclude": [{"os":"mac"}],
            "include": [{"os":"mac","tool":"a"},{"tool":"b"}]
        }});
        let rows = expand(Some(&strategy)).unwrap();
        assert_eq!(
            json!(rows),
            json!([{"os":"linux","tool":"b"},{"os":"mac","tool":"a"}])
        );
    }

    #[test]
    fn rejects_a_product_above_the_job_limit() {
        let strategy = json!({"matrix":{"a":[1,2,3,4,5,6],"b":[1,2,3,4,5,6]}});
        assert_eq!(
            expand(Some(&strategy)).unwrap_err(),
            "invalid or oversized matrix"
        );
    }
}
