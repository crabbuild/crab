//! Browser edits reference field IDs. Never round-trip an entire schema
//! through JavaScript, where large integer defaults can lose precision.
use super::{CatalogError, TableMetadata, Update};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::iceberg) enum Patch {
    Add {
        parent: Option<i32>,
        name: String,
        data_type: String,
        required: bool,
        default: Option<String>,
    },
    Rename {
        id: i32,
        name: String,
    },
    Promote {
        id: i32,
        data_type: String,
    },
    Relax {
        id: i32,
    },
    Drop {
        id: i32,
    },
}

fn invalid(message: &str) -> CatalogError {
    CatalogError::BadRequest(message.into())
}

fn name(value: &str) -> Result<&str, CatalogError> {
    if value.trim().is_empty()
        || value.trim() != value
        || value.len() > 255
        || value.chars().any(char::is_control)
    {
        return Err(invalid(
            "Use a column name of 1–255 bytes without surrounding spaces or control characters",
        ));
    }
    Ok(value)
}

// Only struct members are editable. List elements and map values keep
// their container IDs. Changing map keys could change equality.
fn members(ty: &mut Value, id: i32, adding: bool) -> Option<&mut Vec<Value>> {
    match ty["type"].as_str()? {
        "struct" => {
            let fields = ty["fields"].as_array_mut()?;
            if !adding && fields.iter().any(|field| field["id"] == id) {
                return Some(fields);
            }
            fields.iter_mut().find_map(|field| {
                if adding && field["id"] == id {
                    return field.get_mut("type")?.get_mut("fields")?.as_array_mut();
                }
                members(&mut field["type"], id, adding)
            })
        }
        "list" => {
            if adding && ty["element-id"] == id {
                return ty.get_mut("element")?.get_mut("fields")?.as_array_mut();
            }
            members(&mut ty["element"], id, adding)
        }
        "map" => {
            if adding && ty["value-id"] == id {
                return ty.get_mut("value")?.get_mut("fields")?.as_array_mut();
            }
            members(&mut ty["value"], id, adding)
        }
        _ => None,
    }
}

pub(in crate::iceberg) fn updates(
    base: &TableMetadata,
    patches: &[Patch],
) -> Result<Vec<Update>, CatalogError> {
    if !(1..=64).contains(&patches.len()) {
        return Err(invalid("Review between 1 and 64 changes at a time"));
    }
    let current = base
        .schemas
        .iter()
        .find(|s| s["schema-id"] == base.current_schema_id)
        .ok_or_else(|| invalid("Missing current schema"))?;
    let mut next = current.clone();
    let mut last = base.last_column_id;
    for patch in patches {
        if let Patch::Add {
            parent,
            name: column,
            data_type,
            required,
            default,
        } = patch
        {
            let fields = match parent {
                Some(id) => members(&mut next, *id, true),
                None => next["fields"].as_array_mut(),
            }
            .ok_or_else(|| invalid("Choose an existing struct"))?;
            last = last
                .checked_add(1)
                .ok_or_else(|| invalid("No more field IDs"))?;
            let mut field =
                json!({"name":name(column)?, "type":data_type, "id":last, "required":required});
            if let Some(value) = default {
                if base.format_version < 3 {
                    return Err(invalid("Column defaults require Iceberg v3"));
                }
                let literal: Value = serde_json::from_str(value)
                    .map_err(|_| invalid("Enter the default as a JSON value"))?;
                field["initial-default"] = literal.clone();
                field["write-default"] = literal;
            }
            fields.push(field);
            continue;
        }
        let id = match patch {
            Patch::Rename { id, .. }
            | Patch::Promote { id, .. }
            | Patch::Relax { id }
            | Patch::Drop { id } => *id,
            Patch::Add { .. } => return Err(invalid("Invalid field operation")),
        };
        let unknown = || invalid("Choose an existing column");
        let fields = members(&mut next, id, false).ok_or_else(unknown)?;
        let index = fields
            .iter()
            .position(|field| field["id"] == id)
            .ok_or_else(unknown)?;
        match patch {
            Patch::Rename { name: column, .. } => fields[index]["name"] = json!(name(column)?),
            Patch::Promote { data_type, .. } => fields[index]["type"] = json!(data_type),
            Patch::Relax { .. } => fields[index]["required"] = json!(false),
            Patch::Drop { .. } => {
                fields.remove(index);
                if fields.is_empty() {
                    return Err(invalid("Keep at least one column in each struct"));
                }
            }
            Patch::Add { .. } => return Err(invalid("Invalid field operation")),
        }
    }
    if next == *current {
        return Err(invalid("The changes leave the schema unchanged"));
    }
    let ids = super::schema::columns(&next)?;
    for definition in base
        .partition_specs
        .iter()
        .filter(|s| s["spec-id"] == base.default_spec_id)
        .chain(
            base.sort_orders
                .iter()
                .filter(|s| s["order-id"] == base.default_sort_order_id),
        )
    {
        for field in definition["fields"].as_array().into_iter().flatten() {
            if !ids.iter().any(|id| field["source-id"] == *id) {
                return Err(invalid(
                    "Keep columns used by the active partition spec or sort order",
                ));
            }
        }
    }
    Ok(vec![
        Update::AddSchema {
            schema: next,
            last_column_id: Some(last),
        },
        Update::SetCurrentSchema { schema_id: -1 },
    ])
}
