//! `matrix` stage expansion (Cartesian product).
//!
//! Takes a stage definition containing `matrix:` (a dict of variable
//! names to value lists) and expands it into one concrete stage per
//! Cartesian product combination. Each expanded stage has its
//! `${item.var}` and `${key}` references resolved against the current
//! combination.
//!
//! Example:
//! ```yaml
//! stages:
//!   train:
//!     matrix:
//!       model: [resnet, vgg]
//!       dataset: [imagenet, cifar10]
//!     cmd: "python train.py --model ${item.model} --data ${item.dataset}"
//! ```
//!
//! Produces: `train@resnet-imagenet`, `train@resnet-cifar10`,
//! `train@vgg-imagenet`, `train@vgg-cifar10`.

use serde_yaml::Value;

use crate::StageName;
use crate::template::{TemplateContext, substitute, substitute_cmd};
use crate::{Result, WorkflowError};

#[derive(Debug, Clone, PartialEq)]
struct MatrixItem {
    value: Value,
    suffix: String,
}

/// Expand a `matrix` stage into concrete `(StageName, Value)` pairs.
///
/// `base_name` is the stage key from the YAML (e.g. `"train"`).
/// `matrix_value` is the `matrix:` field — a mapping of variable names
/// to lists of values.
/// `stage_template` is the rest of the stage definition (cmd, deps,
/// outs, etc.) with `${item.var}` / `${key}` placeholders.
/// `global_ctx` is the workflow-level template context for resolving
/// any non-item variables that appear in the template.
///
/// Returns a vec of `(expanded_name, resolved_stage_value)` pairs
/// ready to be parsed as regular stages.
pub fn expand_matrix(
    base_name: &str,
    matrix_value: &Value,
    stage_template: &Value,
    global_ctx: &TemplateContext,
) -> Result<Vec<(StageName, Value)>> {
    let mapping = match matrix_value {
        Value::Mapping(m) => m,
        _ => {
            return Err(WorkflowError::TemplateInvalid {
                key: format!("stage '{base_name}' matrix"),
                origin: "matrix value must be a mapping of variable names to value lists"
                    .to_owned(),
            });
        }
    };

    if mapping.is_empty() {
        return Err(WorkflowError::TemplateInvalid {
            key: format!("stage '{base_name}' matrix"),
            origin: "matrix must contain at least one variable".to_owned(),
        });
    }

    // Extract variable names and their value lists in insertion order.
    let mut var_names: Vec<String> = Vec::with_capacity(mapping.len());
    let mut var_values: Vec<Vec<MatrixItem>> = Vec::with_capacity(mapping.len());

    for (key, val) in mapping {
        let var_name =
            value_to_scalar_string(key).ok_or_else(|| WorkflowError::TemplateInvalid {
                key: format!("stage '{base_name}' matrix"),
                origin: "matrix variable names must be scalar strings".to_owned(),
            })?;

        let values = match val {
            Value::Sequence(seq) => {
                if seq.is_empty() {
                    return Err(WorkflowError::MatrixEmpty {
                        stage: base_name.to_owned(),
                        variable: var_name,
                    });
                }
                seq.iter()
                    .enumerate()
                    .map(|(index, value)| MatrixItem {
                        value: value.clone(),
                        suffix: matrix_item_suffix(&var_name, index, value),
                    })
                    .collect::<Vec<_>>()
            }
            _ => {
                return Err(WorkflowError::TemplateInvalid {
                    key: format!("stage '{base_name}' matrix.{var_name}"),
                    origin: "matrix variable values must be a list".to_owned(),
                });
            }
        };

        var_names.push(var_name);
        var_values.push(values);
    }

    // Compute the Cartesian product of all variable value lists.
    let combinations = cartesian_product(&var_values);

    let mut results = Vec::with_capacity(combinations.len());

    for combo in &combinations {
        // Build the hyphen-joined key: e.g. "resnet-imagenet"
        let key_str = combo
            .iter()
            .map(|item| item.suffix.as_str())
            .collect::<Vec<_>>()
            .join("-");

        // Build the expanded stage name: base@val1-val2
        let expanded_name = make_expanded_name(base_name, &key_str)?;

        // Build item-local context with item.var_name for each variable.
        let item_ctx = build_matrix_context(&var_names, combo, &key_str);

        // Substitute the stage template.
        let resolved = substitute_template(stage_template, &item_ctx, global_ctx, base_name)?;

        results.push((expanded_name, resolved));
    }

    Ok(results)
}

fn matrix_item_suffix(var_name: &str, index: usize, value: &Value) -> String {
    value_to_scalar_string(value).unwrap_or_else(|| format!("{var_name}{index}"))
}

/// Compute the Cartesian product of a list of value lists.
///
/// Given `[[a, b], [1, 2, 3]]`, produces:
/// `[[a, 1], [a, 2], [a, 3], [b, 1], [b, 2], [b, 3]]`
fn cartesian_product<T: Clone>(lists: &[Vec<T>]) -> Vec<Vec<T>> {
    if lists.is_empty() {
        return vec![vec![]];
    }

    let mut result: Vec<Vec<T>> = vec![vec![]];

    for list in lists {
        let mut new_result = Vec::with_capacity(result.len() * list.len());
        for existing in &result {
            for item in list {
                let mut combo = existing.clone();
                combo.push(item.clone());
                new_result.push(combo);
            }
        }
        result = new_result;
    }

    result
}

/// Build an expanded stage name: `base@suffix`.
fn make_expanded_name(base_name: &str, suffix: &str) -> Result<StageName> {
    let sanitized = sanitize_suffix(suffix);
    let full = format!("{base_name}@{sanitized}");
    StageName::parse(&full)
}

/// Sanitize a string for use as a stage name suffix.
///
/// Replaces characters not valid in stage names with underscores.
fn sanitize_suffix(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            result.push(ch);
        } else {
            result.push('_');
        }
    }
    if result.is_empty() {
        result.push('_');
    }
    result
}

/// Build a template context for a matrix combination.
///
/// The context contains:
/// - `item.var_name` for each variable in the matrix
/// - `key` → the hyphen-joined combination string
fn build_matrix_context(var_names: &[String], values: &[MatrixItem], key: &str) -> TemplateContext {
    let mut item_map = serde_yaml::Mapping::new();
    for (name, item) in var_names.iter().zip(values.iter()) {
        item_map.insert(Value::String(name.clone()), item.value.clone());
    }

    let mut vars = serde_yaml::Mapping::new();
    vars.insert(Value::String("item".to_owned()), Value::Mapping(item_map));
    vars.insert(
        Value::String("key".to_owned()),
        Value::String(key.to_owned()),
    );

    TemplateContext::new(
        Value::Mapping(vars),
        Value::Mapping(serde_yaml::Mapping::new()),
        false,
    )
}

/// Recursively substitute `${...}` expressions in a YAML value tree.
///
/// Tries the item-local context first, then falls back to the global
/// context.
fn substitute_template(
    template: &Value,
    item_ctx: &TemplateContext,
    global_ctx: &TemplateContext,
    stage_name: &str,
) -> Result<Value> {
    match template {
        Value::String(s) => {
            let resolved = substitute_with_fallback(s, item_ctx, global_ctx, stage_name)?;
            Ok(Value::String(resolved))
        }
        Value::Mapping(map) => {
            let mut resolved_map = serde_yaml::Mapping::new();
            for (k, v) in map {
                let resolved_key = substitute_template(k, item_ctx, global_ctx, stage_name)?;
                let command_field =
                    matches!(&resolved_key, Value::String(s) if s == "cmd" || s == "on_cache_hit");
                let resolved_val = if command_field {
                    substitute_command_template(v, item_ctx, global_ctx, stage_name)?
                } else {
                    substitute_template(v, item_ctx, global_ctx, stage_name)?
                };
                resolved_map.insert(resolved_key, resolved_val);
            }
            Ok(Value::Mapping(resolved_map))
        }
        Value::Sequence(seq) => {
            let resolved: Result<Vec<Value>> = seq
                .iter()
                .map(|v| substitute_template(v, item_ctx, global_ctx, stage_name))
                .collect();
            Ok(Value::Sequence(resolved?))
        }
        other => Ok(other.clone()),
    }
}

fn substitute_command_template(
    template: &Value,
    item_ctx: &TemplateContext,
    global_ctx: &TemplateContext,
    stage_name: &str,
) -> Result<Value> {
    match template {
        Value::String(s) => {
            let resolved = substitute_command_with_fallback(s, item_ctx, global_ctx, stage_name)?;
            Ok(Value::String(resolved))
        }
        other => substitute_template(other, item_ctx, global_ctx, stage_name),
    }
}

/// Substitute a string, trying the item context first, then global.
fn substitute_with_fallback(
    input: &str,
    item_ctx: &TemplateContext,
    global_ctx: &TemplateContext,
    stage_name: &str,
) -> Result<String> {
    let merged = merge_contexts(item_ctx, global_ctx);
    substitute(input, &merged).map_err(|e| match e {
        WorkflowError::TemplateUndefined { key, .. } => WorkflowError::TemplateUndefined {
            key,
            field: "matrix stage".to_owned(),
            stage: stage_name.to_owned(),
        },
        other => other,
    })
}

fn substitute_command_with_fallback(
    input: &str,
    item_ctx: &TemplateContext,
    global_ctx: &TemplateContext,
    stage_name: &str,
) -> Result<String> {
    let merged = merge_contexts(item_ctx, global_ctx);
    substitute_cmd(input, &merged).map_err(|e| match e {
        WorkflowError::TemplateUndefined { key, .. } => WorkflowError::TemplateUndefined {
            key,
            field: "matrix stage".to_owned(),
            stage: stage_name.to_owned(),
        },
        other => other,
    })
}

/// Merge two contexts: item-local vars take precedence over global.
fn merge_contexts(item_ctx: &TemplateContext, global_ctx: &TemplateContext) -> TemplateContext {
    let item_vars = item_ctx.vars_value();
    let global_vars = global_ctx.vars_value();
    let global_params = global_ctx.params_value();

    let mut merged_vars = serde_yaml::Mapping::new();
    if let Value::Mapping(gv) = global_vars {
        for (k, v) in gv {
            merged_vars.insert(k.clone(), v.clone());
        }
    }
    if let Value::Mapping(gp) = global_params {
        for (k, v) in gp {
            merged_vars.insert(k.clone(), v.clone());
        }
    }

    TemplateContext::new(
        Value::Mapping(merged_vars),
        item_vars.clone(),
        global_ctx.env_enabled(),
    )
}

/// Convert a YAML value to a scalar string if possible.
fn value_to_scalar_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => Some("null".to_owned()),
        _ => None,
    }
}

#[cfg(test)]
#[path = "matrix_tests.rs"]
mod tests;
