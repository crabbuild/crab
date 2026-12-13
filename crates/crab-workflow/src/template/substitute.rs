//! `${...}` expression parser and resolver.
//!
//! Scans a string for `${expr}` patterns, resolves each expression
//! against a [`TemplateContext`], and returns the fully-resolved
//! string. Escaped sequences (`\${...}`) are passed through as
//! literal `${...}` without resolution.
//!
//! Implementation uses a simple state machine — no regex dependency.

use serde_yaml::Value;

use crate::{Result, WorkflowError};

use super::TemplateContext;

/// Resolve all `${...}` expressions in `input` against `ctx`.
///
/// Returns the input string with every `${expr}` replaced by the
/// resolved value from the context. Escaped sequences (`\${...}`)
/// become literal `${...}`.
///
/// Returns `WorkflowError::TemplateUndefined` if any expression
/// references a key not present in the context.
pub fn substitute(input: &str, ctx: &TemplateContext) -> Result<String> {
    substitute_with(input, |normalized| ctx.resolve(normalized))
}

/// Resolve all `${...}` expressions in a command string.
///
/// Scalars keep the normal substitution behavior. Mapping values are
/// unpacked into CLI flags, matching DVC's command-only dictionary
/// unpacking convention.
pub fn substitute_cmd(input: &str, ctx: &TemplateContext) -> Result<String> {
    substitute_with(input, |normalized| {
        let value = ctx.resolve_value(normalized)?;
        command_value_to_string(&value, normalized)
    })
}

fn substitute_with<F>(input: &str, mut resolver: F) -> Result<String>
where
    F: FnMut(&str) -> Result<String>,
{
    let mut output = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Check for escaped `\${`
        if i + 2 < len && bytes[i] == b'\\' && bytes[i + 1] == b'$' && bytes[i + 2] == b'{' {
            // Emit literal `${` and skip past the escape + opening.
            output.push('$');
            output.push('{');
            i += 3;
            // Copy everything up to and including the matching `}`.
            while i < len && bytes[i] != b'}' {
                output.push(bytes[i] as char);
                i += 1;
            }
            if i < len {
                // Push the closing `}`
                output.push('}');
                i += 1;
            }
            continue;
        }

        // Check for `${` expression start.
        if i + 1 < len && bytes[i] == b'$' && bytes[i + 1] == b'{' {
            i += 2; // skip `${`

            // Find the matching `}`.
            let start = i;
            while i < len && bytes[i] != b'}' {
                i += 1;
            }

            let expr = &input[start..i];

            // Skip past the closing `}`.
            if i < len {
                i += 1;
            }

            // Normalize array-index syntax: `key.list[0]` → `key.list.0`
            let normalized = normalize_expr(expr);
            let resolved = resolver(&normalized)?;
            output.push_str(&resolved);
            continue;
        }

        // Regular character — copy through.
        output.push(bytes[i] as char);
        i += 1;
    }

    Ok(output)
}

fn command_value_to_string(value: &Value, expr: &str) -> Result<String> {
    match value {
        Value::Mapping(map) => unpack_mapping(map, ""),
        Value::Sequence(_) => Err(WorkflowError::TemplateInvalid {
            key: format!(
                "command template expression '{expr}' resolves to a sequence; only mappings can be unpacked"
            ),
            origin: "template".into(),
        }),
        Value::Tagged(tagged) => command_value_to_string(&tagged.value, expr),
        other => scalar_to_plain_string(other, expr),
    }
}

fn unpack_mapping(map: &serde_yaml::Mapping, prefix: &str) -> Result<String> {
    let mut args = Vec::new();
    push_mapping_args(map, prefix, &mut args)?;
    Ok(args.join(" "))
}

fn push_mapping_args(
    map: &serde_yaml::Mapping,
    prefix: &str,
    args: &mut Vec<String>,
) -> Result<()> {
    for (key, value) in map {
        let key = key.as_str().ok_or_else(|| WorkflowError::TemplateInvalid {
            key: "command dictionary unpacking requires string keys".to_owned(),
            origin: "template".into(),
        })?;
        let dotted = if prefix.is_empty() {
            key.to_owned()
        } else {
            format!("{prefix}.{key}")
        };

        push_mapping_arg_value(&dotted, value, args)?;
    }
    Ok(())
}

fn push_mapping_arg_value(dotted: &str, value: &Value, args: &mut Vec<String>) -> Result<()> {
    match value {
        Value::Mapping(child) => push_mapping_args(child, dotted, args),
        Value::Sequence(seq) => {
            let values = seq
                .iter()
                .map(sequence_item_to_shell_arg)
                .collect::<Result<Vec<_>>>()?;
            if values.is_empty() {
                args.push(format!("--{dotted}"));
            } else {
                args.push(format!("--{dotted} {}", values.join(" ")));
            }
            Ok(())
        }
        Value::Bool(true) => {
            args.push(format!("--{dotted}"));
            Ok(())
        }
        Value::Tagged(tagged) => push_mapping_arg_value(dotted, &tagged.value, args),
        other => {
            args.push(format!(
                "--{dotted} {}",
                scalar_to_shell_arg(other, dotted)?
            ));
            Ok(())
        }
    }
}

fn sequence_item_to_shell_arg(value: &Value) -> Result<String> {
    match value {
        Value::Mapping(_) | Value::Sequence(_) => Err(WorkflowError::TemplateInvalid {
            key: "command dictionary list values must be scalars".to_owned(),
            origin: "template".into(),
        }),
        Value::Tagged(tagged) => sequence_item_to_shell_arg(&tagged.value),
        other => scalar_to_shell_arg(other, "sequence"),
    }
}

fn scalar_to_plain_string(value: &Value, expr: &str) -> Result<String> {
    match value {
        Value::Null => Ok("null".to_owned()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        Value::String(s) => Ok(s.clone()),
        Value::Tagged(tagged) => scalar_to_plain_string(&tagged.value, expr),
        Value::Mapping(_) | Value::Sequence(_) => Err(WorkflowError::TemplateInvalid {
            key: format!(
                "template expression '{expr}' resolves to a complex value (mapping or sequence), not a scalar"
            ),
            origin: "template".into(),
        }),
    }
}

fn scalar_to_shell_arg(value: &Value, expr: &str) -> Result<String> {
    match value {
        Value::String(s) => Ok(shell_quote(s)),
        other => scalar_to_plain_string(other, expr),
    }
}

fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }

    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Normalize bracket-index syntax to dot-separated paths.
///
/// Converts `key.list[0]` to `key.list.0` so the context resolver
/// can handle it uniformly with dot-path traversal.
fn normalize_expr(expr: &str) -> String {
    if !expr.contains('[') {
        return expr.to_owned();
    }

    let mut result = String::with_capacity(expr.len());
    for ch in expr.chars() {
        match ch {
            '[' => result.push('.'),
            ']' => {} // drop closing bracket
            _ => result.push(ch),
        }
    }
    result
}

#[cfg(test)]
#[path = "substitute_tests.rs"]
mod tests;
