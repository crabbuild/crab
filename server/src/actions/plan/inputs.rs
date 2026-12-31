//! The browser and the planner use the same bounded workflow declarations.
use super::{
    BTreeMap, BTreeSet, Check, Discovery, Fields, Serialize, Value, fields, identifier, names,
    scalar, source, values,
};

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DispatchForm {
    Inputs(Fields),
    Invalid(&'static str),
}

pub(crate) fn dispatch_forms(discovery: &Discovery) -> BTreeMap<String, DispatchForm> {
    let mut forms = BTreeMap::new();
    for workflow in &discovery.workflows {
        let Some(text) = &workflow.source else {
            continue;
        };
        let form = source::parse(text, &mut None).and_then(|(doc, _)| {
            declarations(doc.get("on").ok_or("missing on")?, "workflow_dispatch")
        });
        let entry = match form {
            Ok(None) => continue,
            Ok(Some(mut specs)) => {
                // The form is for display. Preserve integers beyond JavaScript's
                // safe range while the planner keeps the actual numeric default.
                for spec in specs.values_mut() {
                    if let Some(value @ Value::Number(_)) = spec.get_mut("default") {
                        *value = Value::String(value.to_string());
                    }
                }
                DispatchForm::Inputs(specs)
            }
            Err(reason) => DispatchForm::Invalid(reason),
        };
        forms.insert(workflow.path.clone(), entry);
    }
    forms
}

fn declarations(on: &Value, event: &str) -> Check<Option<Fields>> {
    let options = match on {
        Value::Object(map) => map.get(event),
        other => names(Some(other))?.contains(&event).then_some(&Value::Null),
    };
    let Some(options) = options else {
        return Ok(None);
    };
    if !options.is_null() {
        fields(
            options,
            if event == "workflow_call" {
                &["inputs", "outputs", "secrets"]
            } else {
                &["inputs"]
            },
        )?;
    }
    let mut specs = values(options.get("inputs"))?;
    let mut seen = BTreeSet::new();
    for (key, raw) in &mut specs {
        // Only manual inputs default to string. A reusable workflow must
        // explicitly declare the type accepted from its caller.
        if event == "workflow_dispatch"
            && let Some(spec) = raw.as_object_mut()
        {
            spec.entry("type").or_insert_with(|| Value::from("string"));
        }
        let spec = fields(
            raw,
            &["type", "description", "required", "default", "options"],
        )?;
        if !identifier(key)
            || !seen.insert(key.to_ascii_lowercase())
            || spec.get("required").is_some_and(|v| !v.is_boolean())
            || spec.get("description").is_some_and(|v| !v.is_string())
        {
            return Err("invalid input declaration");
        }
        match spec.get("type").and_then(Value::as_str) {
            Some("string" | "number" | "boolean") if !spec.contains_key("options") => {}
            Some("choice") if event == "workflow_dispatch" => {
                if !spec
                    .get("options")
                    .and_then(Value::as_array)
                    .is_some_and(|opts| {
                        !opts.is_empty() && opts.iter().all(|v| v.is_string() && scalar(v))
                    })
                {
                    return Err("choice inputs need a nonempty list of string options");
                }
            }
            None => return Err("input type required"),
            _ => return Err("unsupported input type or options"),
        }
        if spec.get("default").is_some_and(|v| !accepts(raw, v)) {
            return Err("invalid workflow input default");
        }
    }
    Ok(Some(specs))
}

pub(super) fn accepts(spec: &Value, value: &Value) -> bool {
    scalar(value)
        && match spec["type"].as_str() {
            Some("string") => value.is_string(),
            Some("number") => value.is_number(),
            Some("boolean") => value.is_boolean(),
            Some("choice") => spec["options"]
                .as_array()
                .is_some_and(|opts| opts.contains(value)),
            _ => false,
        }
}

/// Adds the inputs that only another trigger of the workflow has. As on GitHub,
/// they are empty.
pub(super) fn complete(on: &Value, inputs: &mut Fields) {
    for event in ["workflow_dispatch", "workflow_call"] {
        let declared = on.get(event).and_then(|options| options.get("inputs"));
        for name in declared
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(Fields::keys)
        {
            if !inputs.keys().any(|known| known.eq_ignore_ascii_case(name)) {
                inputs.insert(name.clone(), Value::Null);
            }
        }
    }
}

/// The typed inputs of a workflow. The planner passes null for an input of a
/// reusable workflow that only a run knows. Its declared type stands in for it.
pub(super) fn resolve(on: &Value, event: &str, mut supplied: Fields) -> Check<Fields> {
    let mut result = Fields::new();
    let specs = declarations(on, event)?.ok_or("workflow does not declare this trigger")?;
    for (key, spec) in specs {
        let value = supplied.remove(&key);
        if event == "workflow_call" && value == Some(Value::Null) {
            let declared = Fields::from_iter([("type".into(), spec["type"].clone())]);
            result.insert(key, Value::Object(declared));
            continue;
        }
        let value = match value.or_else(|| spec.get("default").cloned()) {
            Some(v) if accepts(&spec, &v) => v,
            Some(_) => return Err("invalid workflow input"),
            None if spec.get("required") == Some(&Value::Bool(true)) => {
                return Err("missing required input");
            }
            None => match spec["type"].as_str() {
                Some("boolean") => Value::Bool(false),
                Some("number") => Value::from(0),
                // As on GitHub, an omitted choice is empty too.
                _ => Value::String(String::new()),
            },
        };
        result.insert(key, value);
    }
    if !supplied.is_empty() {
        return Err("undeclared workflow input");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_dispatch_defaults_an_omitted_type_to_string() {
        for event in ["workflow_dispatch", "workflow_call"] {
            let on = json!({(event): {"inputs":{"label":{"default":"draft"}}}});
            let inputs = resolve(&on, event, Fields::new());
            if event == "workflow_dispatch" {
                assert_eq!(inputs.unwrap()["label"], "draft");
            } else {
                assert_eq!(inputs.unwrap_err(), "input type required");
            }
        }
    }

    #[test]
    fn invalid_declarations_cannot_be_bypassed_with_valid_supplied_values() {
        for spec in [
            json!({"type":"number","default":false}),
            json!({"type":"choice","options":["x",1]}),
            json!({"type":"choice","options":["x"],"default":"y"}),
            json!({"type":"string","description":["x"]}),
            json!({"type":"string","options":["x"]}),
        ] {
            let on = json!({"workflow_dispatch":{"inputs":{"test":spec}}});
            let value = if spec["type"] == "number" {
                json!(42)
            } else {
                json!("x")
            };
            let supplied = Fields::from_iter([("test".to_owned(), value)]);
            assert!(
                resolve(&on, "workflow_dispatch", supplied).is_err(),
                "{spec}"
            );
        }
    }

    #[test]
    fn omitted_defaults_stay_typed_and_explicit_false_overrides_true() {
        let on = json!({"workflow_dispatch":{"inputs":{
            "lint":{"type":"boolean","default":true},
            "build":{"type":"number","default":9007199254740993_u64},
            "label":{"type":"string","default":"draft"}
        }}});
        let supplied = Fields::from_iter([("lint".to_owned(), json!(false))]);
        let inputs = resolve(&on, "workflow_dispatch", supplied).unwrap();
        assert_eq!(
            Value::Object(inputs),
            json!({"lint":false,"build":9007199254740993_u64,"label":"draft"})
        );
    }
}
