//! DVC → crab YAML migration.
//!
//! Parses a subset of DVC's `dvc.yaml` schema and converts it to
//! `crab.yaml` format. Handles `foreach`, `matrix`, `vars`,
//! templating passthrough, and maps `always_changed` →
//! `nondeterministic`. Emits warnings for unsupported features.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;
use serde_yaml::Value;

use crate::error::{Result, WorkflowError};

/// A warning emitted during DVC → crab conversion for features that
/// cannot be automatically migrated.
#[derive(Debug, Clone, Serialize)]
pub struct MigrationWarning {
    pub stage: String,
    pub message: String,
}

/// Summary of a DVC → crab migration.
#[derive(Debug, Serialize)]
pub struct MigrationReport {
    pub stages_converted: usize,
    pub warnings: Vec<MigrationWarning>,
    pub output_path: Option<PathBuf>,
}

/// Parse a DVC YAML file and convert it to crab YAML content.
///
/// Returns the generated YAML string and a migration report.
pub fn convert_dvc_to_crab(dvc_content: &str) -> Result<(String, MigrationReport)> {
    let dvc: Value = serde_yaml::from_str(dvc_content)
        .map_err(|source| WorkflowError::DvcYamlParse { source })?;

    validate_top_level_shape(&dvc)?;

    let mut warnings: Vec<MigrationWarning> = Vec::new();
    let mut crab_doc: BTreeMap<String, Value> = BTreeMap::new();
    let mut stages_converted: usize = 0;

    // Convert top-level metadata/file lists that share syntax with crab.
    for key in ["vars", "artifacts", "params", "metrics"] {
        if let Some(value) = dvc.get(key) {
            crab_doc.insert(key.into(), value.clone());
        }
    }

    let mut crab_stages: BTreeMap<String, Value> = BTreeMap::new();

    // Convert `stages:` when present. DVC also allows dvc.yaml files
    // that only declare artifacts, metrics, params, or plots.
    if let Some(stages_value) = dvc.get("stages") {
        let stages =
            stages_value
                .as_mapping()
                .ok_or_else(|| WorkflowError::DvcMigrationInvalid {
                    key: "dvc.yaml `stages:` must be a mapping".into(),
                    origin: "dvc.yaml".into(),
                })?;

        for (name_val, stage_val) in stages {
            let name = name_val
                .as_str()
                .ok_or_else(|| WorkflowError::DvcMigrationInvalid {
                    key: "dvc_stage_name_invalid".to_owned(),
                    origin: "stages contains a non-string name".to_owned(),
                })?
                .to_owned();

            let Some(stage_map) = stage_val.as_mapping() else {
                warnings.push(MigrationWarning {
                    stage: name.clone(),
                    message: "stage is not a mapping; skipped".into(),
                });
                continue;
            };

            let converted = convert_stage(&name, stage_map, &mut warnings)?;
            crab_stages.insert(name, converted);
            stages_converted += 1;
        }
    }

    if !crab_stages.is_empty() {
        crab_doc.insert(
            "stages".into(),
            serde_yaml::to_value(&crab_stages)
                .map_err(|source| WorkflowError::DvcYamlSerialize { source })?,
        );
    }

    // Convert top-level `plots:` if present (simplified passthrough).
    if let Some(plots) = dvc.get("plots") {
        crab_doc.insert("plots".into(), plots.clone());
    }

    if crab_doc.is_empty() {
        return Err(WorkflowError::DvcMigrationInvalid {
            key: "dvc.yaml did not contain supported workflow metadata".into(),
            origin: "dvc.yaml".into(),
        });
    }

    let yaml_out = serde_yaml::to_string(&crab_doc)
        .map_err(|source| WorkflowError::DvcYamlSerialize { source })?;

    let report = MigrationReport {
        stages_converted,
        warnings,
        output_path: None,
    };

    Ok((yaml_out, report))
}

fn validate_top_level_shape(dvc: &Value) -> Result<()> {
    let Some(map) = dvc.as_mapping() else {
        return Err(WorkflowError::DvcMigrationInvalid {
            key: "dvc_schema_unsupported".to_owned(),
            origin: "dvc.yaml must be a mapping".to_owned(),
        });
    };
    for key in map.keys() {
        let Some(key) = key.as_str() else {
            return Err(WorkflowError::DvcMigrationInvalid {
                key: "dvc_schema_unsupported".to_owned(),
                origin: "dvc.yaml contains a non-string top-level key".to_owned(),
            });
        };
        if !matches!(
            key,
            "vars" | "artifacts" | "params" | "metrics" | "plots" | "stages"
        ) {
            return Err(WorkflowError::DvcMigrationInvalid {
                key: "dvc_schema_unsupported".to_owned(),
                origin: format!("dvc.yaml top-level field `{key}` is not representable"),
            });
        }
        let value = map.get(Value::String(key.to_owned())).ok_or_else(|| {
            WorkflowError::DvcMigrationInvalid {
                key: "dvc_schema_unsupported".to_owned(),
                origin: format!("dvc.yaml top-level field `{key}` is missing"),
            }
        })?;
        let valid = match key {
            "vars" => value.is_sequence(),
            "artifacts" | "stages" => value.is_mapping(),
            "params" | "metrics" => value
                .as_sequence()
                .is_some_and(|values| values.iter().all(Value::is_string)),
            "plots" => value.is_sequence(),
            _ => false,
        };
        if !valid {
            return Err(WorkflowError::DvcMigrationInvalid {
                key: "dvc_schema_shape_unsupported".to_owned(),
                origin: format!("dvc.yaml top-level field `{key}` has an unsupported shape"),
            });
        }
    }
    Ok(())
}

/// Convert a single DVC stage mapping to crab format.
fn convert_stage(
    name: &str,
    stage: &serde_yaml::Mapping,
    warnings: &mut Vec<MigrationWarning>,
) -> Result<Value> {
    let mut out = serde_yaml::Mapping::new();
    let mut live_paths = Vec::new();

    for (key_val, val) in stage {
        let Some(key) = key_val.as_str() else {
            continue;
        };

        match key {
            // Direct copy fields.
            "deps" | "params" | "metrics" | "wdir" | "frozen" | "desc" | "meta" | "vars"
            | "plots" | "foreach" | "matrix" => {
                validate_stage_field_shape(name, key, val)?;
                out.insert(key_val.clone(), val.clone());
            }

            // `cmd:` — strings and DVC shell lists pass through.
            "cmd" => {
                validate_cmd_shape(name, val)?;
                out.insert(key_val.clone(), val.clone());
            }

            // `outs:` — normalize DVC path-key settings.
            "outs" => {
                let converted_outs = convert_outs(name, val, warnings)?;
                out.insert(key_val.clone(), converted_outs);
            }

            // `always_changed:` → `nondeterministic:`.
            "always_changed" => {
                if !val.is_bool() {
                    return Err(WorkflowError::DvcMigrationInvalid {
                        key: "dvc_stage_field_shape_unsupported".to_owned(),
                        origin: format!("stage '{name}' always_changed must be a boolean"),
                    });
                }
                out.insert(Value::String("nondeterministic".into()), val.clone());
            }

            // `do:` — the stage template inside a foreach block.
            "do" => {
                // Recursively convert the `do:` block.
                if let Some(do_map) = val.as_mapping() {
                    let converted_do = convert_stage(name, do_map, warnings)?;
                    out.insert(key_val.clone(), converted_do);
                } else {
                    return Err(WorkflowError::DvcMigrationInvalid {
                        key: "dvc_stage_do_shape_unsupported".to_owned(),
                        origin: format!("stage '{name}' do must be a mapping"),
                    });
                }
            }

            // Unsupported DVC-specific features — emit warnings.
            "live" => {
                live_paths.extend(convert_live_paths(name, val, warnings));
            }

            // Unknown fields cannot be preserved safely: Crab's parser is
            // strict, and passing an unrecognized DVC field through would
            // either produce an invalid file or hide a semantic mismatch.
            other => {
                return Err(WorkflowError::DvcMigrationInvalid {
                    key: "dvc_stage_field_unsupported".to_owned(),
                    origin: format!("stage '{name}' field '{other}' is not representable"),
                });
            }
        }
    }

    append_live_outputs(name, &mut out, &live_paths, warnings);

    Ok(Value::Mapping(out))
}

/// Convert DVC `outs:` list, emitting warnings for unsupported fields.
fn convert_outs(
    stage_name: &str,
    val: &Value,
    warnings: &mut Vec<MigrationWarning>,
) -> Result<Value> {
    let Some(seq) = val.as_sequence() else {
        return Err(WorkflowError::DvcMigrationInvalid {
            key: "dvc_output_shape_unsupported".to_owned(),
            origin: format!("stage '{stage_name}' outs must be a sequence"),
        });
    };

    let mut converted: Vec<Value> = Vec::with_capacity(seq.len());

    for item in seq {
        match item {
            // Structured outputs can be DVC's path-key form
            // (`out.bin: {cache: false}`) or an explicit `path:`
            // mapping. Normalize both to Crab's strict shape.
            Value::Mapping(m) => {
                if let Some(path) = mapping_string(m, "path") {
                    let filtered = filter_dvc_out_settings(stage_name, &path, m, warnings)?;
                    converted.push(structured_out(&path, filtered));
                    continue;
                }

                for (k, v) in m {
                    let Some(path) = k.as_str() else {
                        return Err(WorkflowError::DvcMigrationInvalid {
                            key: "dvc_output_path_invalid".to_owned(),
                            origin: format!("stage '{stage_name}' output path is not a string"),
                        });
                    };
                    if let Some(settings) = v.as_mapping() {
                        let filtered =
                            filter_dvc_out_settings(stage_name, path, settings, warnings)?;
                        if filtered.is_empty() {
                            converted.push(Value::String(path.to_owned()));
                        } else {
                            converted.push(structured_out(path, filtered));
                        }
                    } else {
                        converted.push(Value::String(path.to_owned()));
                    }
                }
            }
            // Simple strings are the only unstructured output form Crab
            // accepts. Other shapes would otherwise be silently reinterpreted.
            Value::String(_) => converted.push(item.clone()),
            _ => {
                return Err(WorkflowError::DvcMigrationInvalid {
                    key: "dvc_output_shape_unsupported".to_owned(),
                    origin: format!("stage '{stage_name}' output is not a path or mapping"),
                });
            }
        }
    }

    Ok(Value::Sequence(converted))
}

fn validate_cmd_shape(stage_name: &str, value: &Value) -> Result<()> {
    let valid = match value {
        Value::String(_) => true,
        Value::Sequence(values) => values.iter().all(Value::is_string),
        Value::Mapping(map) => {
            map.keys().all(|key| key.as_str() == Some("argv"))
                && map
                    .get(Value::String("argv".to_owned()))
                    .and_then(Value::as_sequence)
                    .is_some_and(|argv| !argv.is_empty() && argv.iter().all(Value::is_string))
        }
        _ => false,
    };
    if valid {
        return Ok(());
    }
    Err(WorkflowError::DvcMigrationInvalid {
        key: "dvc_command_shape_unsupported".to_owned(),
        origin: format!("stage '{stage_name}' cmd is not a supported shell or argv form"),
    })
}

fn validate_stage_field_shape(stage_name: &str, field: &str, value: &Value) -> Result<()> {
    let valid = match field {
        "deps" => value.as_sequence().is_some_and(|values| {
            values.iter().all(|item| match item {
                Value::String(_) => true,
                Value::Mapping(map) => {
                    let supported = ["path", "crab", "git", "url", "oci", "stage_out"];
                    map.len() == 1
                        && map
                            .keys()
                            .all(|key| key.as_str().is_some_and(|key| supported.contains(&key)))
                }
                _ => false,
            })
        }),
        "params" | "metrics" | "plots" => value.is_sequence(),
        "wdir" | "desc" => value.is_string(),
        "frozen" => value.is_bool(),
        "meta" | "vars" | "foreach" | "matrix" => true,
        _ => true,
    };
    if valid {
        return Ok(());
    }
    Err(WorkflowError::DvcMigrationInvalid {
        key: "dvc_stage_field_shape_unsupported".to_owned(),
        origin: format!("stage '{stage_name}' field '{field}' has an unsupported shape"),
    })
}

fn mapping_string(map: &serde_yaml::Mapping, key: &str) -> Option<String> {
    map.get(Value::String(key.to_owned()))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn convert_live_paths(
    stage_name: &str,
    val: &Value,
    warnings: &mut Vec<MigrationWarning>,
) -> Vec<String> {
    let mut paths = Vec::new();
    collect_live_paths(stage_name, val, warnings, &mut paths);
    paths
}

fn collect_live_paths(
    stage_name: &str,
    val: &Value,
    warnings: &mut Vec<MigrationWarning>,
    paths: &mut Vec<String>,
) {
    match val {
        Value::String(path) => {
            push_live_path(paths, path);
        }
        Value::Bool(true) => {
            push_live_path(paths, "dvclive");
        }
        Value::Bool(false) | Value::Null => {}
        Value::Sequence(seq) => {
            for item in seq {
                collect_live_paths(stage_name, item, warnings, paths);
            }
        }
        Value::Mapping(map) => {
            if let Some(path) = mapping_string(map, "path").or_else(|| mapping_string(map, "dir")) {
                push_live_path(paths, &path);
                return;
            }

            let mut saw_path_key = false;
            let mut only_options = true;
            for (key, _) in map {
                let Some(key) = key.as_str() else {
                    only_options = false;
                    warnings.push(MigrationWarning {
                        stage: stage_name.into(),
                        message: "non-string `live:` key removed".into(),
                    });
                    continue;
                };

                if is_live_option_key(key) {
                    continue;
                }

                saw_path_key = true;
                only_options = false;
                push_live_path(paths, key);
            }

            if !saw_path_key && only_options {
                push_live_path(paths, "dvclive");
            }
        }
        _ => {
            warnings.push(MigrationWarning {
                stage: stage_name.into(),
                message: "`live:` shape is not supported; removed".into(),
            });
        }
    }
}

fn push_live_path(paths: &mut Vec<String>, path: &str) {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return;
    }
    if !paths
        .iter()
        .any(|existing| same_path_text(existing, trimmed))
    {
        paths.push(trimmed.to_owned());
    }
}

fn is_live_option_key(key: &str) -> bool {
    matches!(
        key,
        "summary"
            | "html"
            | "report"
            | "resume"
            | "cache_images"
            | "save_dvc_exp"
            | "monitor_system"
    )
}

fn append_live_outputs(
    stage_name: &str,
    out: &mut serde_yaml::Mapping,
    live_paths: &[String],
    warnings: &mut Vec<MigrationWarning>,
) {
    for live_path in live_paths {
        append_sequence_value(
            stage_name,
            out,
            "outs",
            live_path,
            live_directory_out(live_path),
            warnings,
        );

        let metrics_path = live_child_path(live_path, "metrics.json");
        append_sequence_value(
            stage_name,
            out,
            "metrics",
            &metrics_path,
            Value::String(metrics_path.clone()),
            warnings,
        );

        let plots_path = live_child_path(live_path, "plots");
        append_sequence_value(
            stage_name,
            out,
            "plots",
            &plots_path,
            Value::String(plots_path.clone()),
            warnings,
        );
    }
}

fn append_sequence_value(
    stage_name: &str,
    out: &mut serde_yaml::Mapping,
    field: &str,
    path: &str,
    value: Value,
    warnings: &mut Vec<MigrationWarning>,
) {
    let field_key = Value::String(field.to_owned());
    match out.get_mut(&field_key) {
        Some(Value::Sequence(seq)) => {
            if !sequence_contains_path(seq, path) {
                seq.push(value);
            }
        }
        Some(_) => {
            warnings.push(MigrationWarning {
                stage: stage_name.into(),
                message: format!("cannot append migrated `live:` path to non-list `{field}:`"),
            });
        }
        None => {
            out.insert(field_key, Value::Sequence(vec![value]));
        }
    }
}

fn sequence_contains_path(seq: &[Value], path: &str) -> bool {
    seq.iter()
        .filter_map(value_path)
        .any(|existing| same_path_text(&existing, path))
}

fn value_path(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Mapping(map) => mapping_string(map, "path").or_else(|| {
            if map.len() == 1 {
                map.keys().next().and_then(Value::as_str).map(str::to_owned)
            } else {
                None
            }
        }),
        _ => None,
    }
}

fn same_path_text(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

fn live_child_path(live_path: &str, child: &str) -> String {
    let base = live_path.trim_end_matches('/');
    if base.is_empty() {
        child.to_owned()
    } else {
        format!("{base}/{child}")
    }
}

fn live_directory_out(path: &str) -> Value {
    let mut settings = serde_yaml::Mapping::new();
    settings.insert(
        Value::String("kind".to_owned()),
        Value::String("directory".to_owned()),
    );
    structured_out(path, settings)
}

fn filter_dvc_out_settings(
    stage_name: &str,
    path: &str,
    settings: &serde_yaml::Mapping,
    warnings: &mut Vec<MigrationWarning>,
) -> Result<serde_yaml::Mapping> {
    let mut filtered = serde_yaml::Mapping::new();
    for (sk, sv) in settings {
        let setting_key = sk.as_str().unwrap_or("");
        match setting_key {
            "path" | "desc" => {}
            // DVC may materialize these identities in a generated dvc.yaml.
            // They remain source verification inputs in the inventory, never
            // Crab output metadata or content hashes.
            "md5" | "size" | "isexec" => {
                warnings.push(MigrationWarning {
                    stage: stage_name.to_owned(),
                    message: format!(
                        "DVC output field `{setting_key}` for `{path}` is retained only for source verification"
                    ),
                });
            }
            "cache" | "push" | "persist" | "kind" | "max_bytes" | "remote" => {
                filtered.insert(sk.clone(), sv.clone());
            }
            "checkpoint" => {
                return Err(WorkflowError::DvcMigrationInvalid {
                    key: "dvc_checkpoint_unsupported".to_owned(),
                    origin: format!(
                        "stage '{stage_name}' output '{path}' declares checkpoint semantics"
                    ),
                });
            }
            _ => {
                return Err(WorkflowError::DvcMigrationInvalid {
                    key: "dvc_output_field_unsupported".to_owned(),
                    origin: format!(
                        "stage '{stage_name}' output '{path}' field '{setting_key}' is not representable"
                    ),
                });
            }
        }
    }
    Ok(filtered)
}

fn structured_out(path: &str, settings: serde_yaml::Mapping) -> Value {
    let mut out = serde_yaml::Mapping::new();
    out.insert(
        Value::String("path".to_owned()),
        Value::String(path.to_owned()),
    );
    for (key, value) in settings {
        out.insert(key, value);
    }
    Value::Mapping(out)
}

#[cfg(test)]
#[path = "dvc_migration_tests.rs"]
mod tests;
