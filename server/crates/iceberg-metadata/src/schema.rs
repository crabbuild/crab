//! Field identity and default values must survive schema changes. A reader
//! can project a historical file using any retained schema.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{MetadataError, TableMetadata, invalid};
use crate::primitive::{Cell, Kind};

type Fields<'a> = BTreeMap<i32, Field<'a>>;

#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Member(Option<i32>),
    Element(i32),
    Key(i32),
    Value(i32),
}

#[derive(Clone, Copy, PartialEq)]
enum Type<'a> {
    Primitive(Kind),
    Other(&'a str),
    Struct,
    List(i32),
    Map(i32, i32),
}

struct Field<'a> {
    slot: Slot,
    ty: Type<'a>,
    required: bool,
    initial: Cell,
    has_write: bool,
}

fn id(value: &Value, key: &str) -> Result<i32, MetadataError> {
    value[key]
        .as_i64()
        .and_then(|id| i32::try_from(id).ok())
        .filter(|id| *id >= 0)
        .ok_or_else(|| invalid(format!("Invalid Iceberg {key}")))
}

fn required(value: &Value, key: &str) -> Result<bool, MetadataError> {
    value[key]
        .as_bool()
        .ok_or_else(|| invalid(format!("Invalid Iceberg {key}")))
}

fn kind(ty: &Value) -> Result<Type<'_>, MetadataError> {
    if let Some(name) = ty.as_str() {
        if Kind::null_defaults_only(name) {
            return Ok(Type::Other(name));
        }
        return Kind::parse(name)
            .map(Type::Primitive)
            .map_err(|_| invalid("Invalid Iceberg primitive type"));
    }
    match ty["type"].as_str() {
        Some("struct") => Ok(Type::Struct),
        Some("list") => Ok(Type::List(id(ty, "element-id")?)),
        Some("map") => Ok(Type::Map(id(ty, "key-id")?, id(ty, "value-id")?)),
        _ => Err(invalid("Unknown Iceberg schema type")),
    }
}

fn literal(ty: &Value, value: &Value, nullable: bool) -> Result<Cell, MetadataError> {
    if nullable && value.is_null() {
        return Ok(Cell::Null);
    }
    let bad = || invalid("Invalid Iceberg default for field type");
    match kind(ty)? {
        Type::Primitive(k) => return k.literal(value).map_err(|_| bad()),
        Type::Other(_) => return Err(bad()),
        // Defaults belong to the child fields, never to an inline struct.
        Type::Struct if !value.as_object().is_some_and(|v| v.is_empty()) => return Err(bad()),
        Type::Struct => (),
        Type::List(_) => {
            let optional = !required(ty, "element-required")?;
            for item in value.as_array().ok_or_else(bad)? {
                literal(&ty["element"], item, optional)?;
            }
        }
        Type::Map(..) => {
            let keys = value["keys"].as_array().ok_or_else(bad)?;
            let values = value["values"].as_array().ok_or_else(bad)?;
            if keys.len() != values.len() || value.as_object().is_none_or(|v| v.len() != 2) {
                return Err(bad());
            }
            let optional = !required(ty, "value-required")?;
            let mut seen = BTreeSet::new();
            for (key, item) in keys.iter().zip(values) {
                if !seen.insert(literal(&ty["key"], key, false)?) {
                    return Err(bad());
                }
                literal(&ty["value"], item, optional)?;
            }
        }
    }
    Ok(Cell::Binary(
        serde_json::to_vec(value).map_err(|_| bad())?.into(),
    ))
}

fn members<'a>(
    fields: &mut Fields<'a>,
    parent: Option<i32>,
    ty: &'a Value,
) -> Result<(), MetadataError> {
    let mut names = BTreeSet::new();
    for child in ty["fields"]
        .as_array()
        .ok_or_else(|| invalid("Expected a struct with fields"))?
    {
        let name = child["name"]
            .as_str()
            .ok_or_else(|| invalid("Missing Iceberg field name"))?;
        if !names.insert(name) {
            return Err(invalid("Duplicate Iceberg field name"));
        }
        insert(
            fields,
            id(child, "id")?,
            Slot::Member(parent),
            &child["type"],
            required(child, "required")?,
            child,
        )?;
    }
    Ok(())
}

fn insert<'a>(
    fields: &mut Fields<'a>,
    id: i32,
    slot: Slot,
    ty: &'a Value,
    required_field: bool,
    defaults: &Value,
) -> Result<(), MetadataError> {
    // Iceberg reserves the top 200 IDs for reader metadata such as _row_id.
    if id > i32::MAX - 200 || fields.contains_key(&id) {
        return Err(invalid("Reserved or duplicate Iceberg field ID"));
    }
    let t = kind(ty)?;
    if required_field && t == Type::Other("unknown") {
        return Err(invalid("Iceberg unknown fields must be optional"));
    }
    let initial = literal(ty, &defaults["initial-default"], true)?;
    let write = literal(ty, &defaults["write-default"], true)?;
    if required_field
        && ((defaults.get("initial-default").is_some() && initial == Cell::Null)
            || (defaults.get("write-default").is_some() && write == Cell::Null))
    {
        return Err(invalid("Required Iceberg fields cannot default to null"));
    }
    if required_field
        && let Slot::Member(Some(parent)) = slot
        && let Some(outer) = fields.get(&parent)
        && ((outer.initial != Cell::Null && initial == Cell::Null)
            || (outer.has_write && write == Cell::Null))
    {
        return Err(invalid(
            "Iceberg struct default lacks a required child default",
        ));
    }
    fields.insert(
        id,
        Field {
            slot,
            ty: t,
            required: required_field,
            initial,
            has_write: write != Cell::Null,
        },
    );
    match t {
        Type::Struct => members(fields, Some(id), ty),
        Type::List(element) => insert(
            fields,
            element,
            Slot::Element(id),
            &ty["element"],
            required(ty, "element-required")?,
            &Value::Null,
        ),
        Type::Map(key, value) => {
            insert(fields, key, Slot::Key(id), &ty["key"], true, &Value::Null)?;
            insert(
                fields,
                value,
                Slot::Value(id),
                &ty["value"],
                required(ty, "value-required")?,
                &Value::Null,
            )
        }
        _ => Ok(()),
    }
}

fn index(schema: &Value) -> Result<Fields<'_>, MetadataError> {
    if schema["type"] != "struct" {
        return Err(invalid("An Iceberg schema must be a struct"));
    }
    let mut fields = Fields::new();
    members(&mut fields, None, schema)?;
    if let Some(ids) = schema.get("identifier-field-ids") {
        let mut seen = BTreeSet::new();
        for value in ids
            .as_array()
            .ok_or_else(|| invalid("Expected identifier field IDs"))?
        {
            let id = value
                .as_i64()
                .and_then(|v| i32::try_from(v).ok())
                .ok_or_else(|| invalid("Invalid Iceberg identifier field ID"))?;
            if !seen.insert(id) {
                return Err(invalid("Duplicate Iceberg identifier field ID"));
            }
            let mut field = fields
                .get(&id)
                .ok_or_else(|| invalid("Unknown Iceberg identifier field ID"))?;
            if matches!(
                field.ty,
                Type::Primitive(Kind::Float | Kind::Double)
                    | Type::Other("variant" | "unknown")
                    | Type::List(_)
                    | Type::Map(..)
                    | Type::Struct
            ) {
                return Err(invalid(
                    "Expected a non-floating primitive Iceberg identifier",
                ));
            }
            // An identifier must yield exactly one non-null value per row.
            loop {
                let Slot::Member(parent) = field.slot else {
                    return Err(invalid(
                        "Iceberg identifiers cannot be nested in lists or maps",
                    ));
                };
                if !field.required {
                    return Err(invalid(
                        "Iceberg identifiers and enclosing structs must be required",
                    ));
                }
                let Some(parent) = parent else { break };
                field = fields
                    .get(&parent)
                    .ok_or_else(|| invalid("Missing identifier parent"))?;
            }
        }
    }
    Ok(fields)
}

impl Field<'_> {
    fn promotes_to(&self, other: &Self, version: u8) -> bool {
        match (self.ty, other.ty) {
            (Type::Primitive(a), Type::Primitive(b)) => a.promotes_to(b, version),
            (Type::Other("unknown"), _) => version >= 3,
            _ => self.ty == other.ty,
        }
    }

    fn check_identity(&self, other: &Self) -> Result<(), MetadataError> {
        if self.slot != other.slot {
            return Err(invalid(
                "Iceberg field ID moved to a different parent or role",
            ));
        }
        let same = match (self.ty, other.ty) {
            (Type::Primitive(from), Type::Primitive(to)) => {
                from.preserves(&self.initial, to, &other.initial)
            }
            _ => self.initial == other.initial,
        };
        if same {
            return Ok(());
        }
        Err(invalid("Iceberg initial-default cannot change"))
    }
}

// Iceberg Java assigns sibling IDs before descending into nested types.
// Only create requests have provisional IDs. Registration, evolution and
// the commit of a staged table must preserve already written field IDs.
pub(super) fn assign_ids(
    schema: &mut Value,
    spec: &mut Value,
    order: &mut Value,
) -> Result<(), MetadataError> {
    let mut ids = BTreeMap::new();
    assign_type(schema, &mut ids)?;
    if schema["type"] != "struct" {
        return Err(invalid("An Iceberg schema must be a struct"));
    }
    schema["schema-id"] = 0.into();
    let rebind = |source: &mut Value| {
        let original = source.as_i64().and_then(|v| i32::try_from(v).ok());
        let fresh = original
            .and_then(|v| ids.get(&v))
            .ok_or_else(|| invalid("Unknown source field ID in table creation"))?;
        *source = (*fresh).into();
        Ok::<_, MetadataError>(())
    };
    if let Some(identifiers) = schema.get_mut("identifier-field-ids") {
        for source in identifiers
            .as_array_mut()
            .ok_or_else(|| invalid("Expected identifier field IDs"))?
        {
            rebind(source)?;
        }
    }
    for (layout, key, initial) in [(spec, "spec-id", 0), (order, "order-id", 1)] {
        let fields = layout
            .get_mut("fields")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("Expected a fields list"))?;
        let layout_id = if fields.is_empty() { 0 } else { initial };
        for field in fields {
            let field = field
                .as_object_mut()
                .ok_or_else(|| invalid("Expected a layout field"))?;
            rebind(
                field
                    .get_mut("source-id")
                    .ok_or_else(|| invalid("Missing source field ID"))?,
            )?;
            if key == "spec-id" {
                // Let the initial spec allocate IDs in field order. Supplied
                // IDs may belong to another table's partition history.
                field.remove("field-id");
            }
        }
        layout[key] = layout_id.into();
    }
    Ok(())
}

fn assign_type(ty: &mut Value, ids: &mut BTreeMap<i32, i32>) -> Result<(), MetadataError> {
    let mut assign = |field: &mut Value, key: &str| {
        let old = id(field, key)?;
        let next = i32::try_from(ids.len() + 1).map_err(|_| invalid("Too many Iceberg fields"))?;
        if old > i32::MAX - 200 || ids.insert(old, next).is_some() {
            return Err(invalid("Reserved or duplicate Iceberg field ID"));
        }
        field[key] = next.into();
        Ok(())
    };
    match kind(ty)? {
        Type::Struct => {
            let fields = ty["fields"]
                .as_array_mut()
                .ok_or_else(|| invalid("Expected a struct with fields"))?;
            for field in &mut *fields {
                assign(field, "id")?;
            }
            for field in fields {
                assign_type(&mut field["type"], ids)?;
            }
        }
        Type::List(_) => {
            assign(ty, "element-id")?;
            assign_type(&mut ty["element"], ids)?;
        }
        Type::Map(..) => {
            assign(ty, "key-id")?;
            assign(ty, "value-id")?;
            assign_type(&mut ty["key"], ids)?;
            assign_type(&mut ty["value"], ids)?;
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn columns(schema: &Value) -> Result<Vec<i32>, MetadataError> {
    Ok(index(schema)?.into_keys().collect())
}

pub(super) fn evolve(
    metadata: &TableMetadata,
    next: &Value,
    adding: bool,
) -> Result<i32, MetadataError> {
    let fields = index(next)?;
    let highest = fields.keys().next_back().copied().unwrap_or(0);
    let Some(current) = metadata
        .schemas
        .iter()
        .find(|s| s["schema-id"] == metadata.current_schema_id)
    else {
        return Ok(highest);
    };
    let before = index(current)?;
    for (&id, field) in &fields {
        if let Some(old) = before.get(&id) {
            if !old.promotes_to(field, metadata.format_version) || (!old.required && field.required)
            {
                return Err(invalid(format!(
                    "Incompatible Iceberg field change for ID {id}"
                )));
            }
            old.check_identity(field)?;
            if old.ty == Type::Primitive(Kind::Date)
                && field.ty != old.ty
                && metadata
                    .partition_specs
                    .iter()
                    .filter_map(|s| s["fields"].as_array())
                    .flatten()
                    .any(|f| {
                        f["source-id"] == id
                            && f["transform"]
                                .as_str()
                                .is_some_and(|s| s.starts_with("bucket["))
                    })
            {
                return Err(invalid("Cannot promote a bucket-partitioned Iceberg date"));
            }
        } else {
            if adding && id <= metadata.last_column_id {
                return Err(invalid(format!("Reused Iceberg field ID {id}")));
            }
            // A required child of a newly added nullable struct only exists
            // when its parent is present. Existing structs need defaults.
            if let Slot::Member(parent) = field.slot
                && parent.is_none_or(|id| before.contains_key(&id))
                && field.required
                && (field.initial == Cell::Null || !field.has_write)
            {
                return Err(invalid(
                    "New required Iceberg fields need initial-default and write-default",
                ));
            }
        }
    }
    Ok(highest)
}

pub(super) fn validate(metadata: &TableMetadata) -> Result<(), MetadataError> {
    if !(0..=i32::MAX - 200).contains(&metadata.last_column_id) {
        return Err(invalid("Invalid Iceberg last-column-id"));
    }
    let mut schemas = BTreeSet::new();
    let mut known = Fields::new();
    for schema in &metadata.schemas {
        if !schemas.insert(id(schema, "schema-id")?) {
            return Err(invalid("Duplicate Iceberg schema ID"));
        }
        for (id, field) in index(schema)? {
            if id > metadata.last_column_id {
                return Err(invalid("Iceberg field ID exceeds last-column-id"));
            }
            // Imported schemas need not be listed in evolution order. Keep
            // the widest type so a third schema cannot fork a promotion.
            if let Some(old) = known.get(&id) {
                if old.promotes_to(&field, metadata.format_version) {
                    old.check_identity(&field)?;
                } else if field.promotes_to(old, metadata.format_version) {
                    field.check_identity(old)?;
                    continue;
                } else {
                    return Err(invalid("Incompatible Iceberg types for retained field ID"));
                }
            }
            known.insert(id, field);
        }
    }
    if !schemas.contains(&metadata.current_schema_id)
        || metadata
            .snapshots
            .iter()
            .any(|s| s.schema_id.is_some_and(|id| !schemas.contains(&id)))
    {
        return Err(invalid("Missing current or snapshot Iceberg schema"));
    }
    Ok(())
}
