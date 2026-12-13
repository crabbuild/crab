use apache_avro::{Schema, types::Value};
use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;
use parquet::{
    basic::{ConvertedType as C, LogicalType as L, TimeUnit, Type as P},
    schema::types::ColumnDescriptor,
};
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Cell {
    Null,
    Boolean(bool),
    Number(i128),
    Binary(Bytes),
}

impl Cell {
    pub(super) fn weight(&self) -> u64 {
        size_of::<Self>() as u64
            + match self {
                Self::Binary(b) => b.len() as u64,
                _ => 0,
            }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Boolean,
    Int,
    Long,
    String,
    Binary,
    Fixed(usize),
    Uuid,
    Decimal(i32, i32),
    Date,
    Time,
    Timestamp { nanos: bool, utc: bool },
}

impl Kind {
    fn parse(name: &str) -> ParseResult<Self> {
        Ok(match name {
            "boolean" => Self::Boolean,
            "int" => Self::Int,
            "long" => Self::Long,
            "string" => Self::String,
            "binary" => Self::Binary,
            "uuid" => Self::Uuid,
            "date" => Self::Date,
            "time" => Self::Time,
            "timestamp" | "timestamptz" | "timestamp_ns" | "timestamptz_ns" => Self::Timestamp {
                nanos: name.ends_with("_ns"),
                utc: name.contains("tz"),
            },
            _ if let Some(size) = name
                .strip_prefix("fixed[")
                .and_then(|s| s.strip_suffix(']')) =>
            {
                Self::Fixed(size.trim().parse()?)
            }
            _ if let Some((p, s)) = name
                .strip_prefix("decimal(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.split_once(',')) =>
            {
                let (precision, scale) = (p.trim().parse::<i32>()?, s.trim().parse::<i32>()?);
                if !(1..=38).contains(&precision) || !(0..=precision).contains(&scale) {
                    return Err("Invalid decimal key type".into());
                }
                Self::Decimal(precision, scale)
            }
            _ => return Err("Unsupported equality delete field type".into()),
        })
    }

    fn merge(self, other: Self) -> ParseResult<Self> {
        match (self, other) {
            (Self::Int, Self::Long) | (Self::Long, Self::Int) => Ok(Self::Long),
            (Self::Decimal(a, s), Self::Decimal(b, t)) if s == t => Ok(Self::Decimal(a.max(b), s)),
            _ if self == other => Ok(self),
            _ => Err("Incompatible equality key type across schemas".into()),
        }
    }
}

pub(super) struct Column {
    pub id: i32,
    kind: Kind,
    missing: Option<Cell>,
    identity: bool,
}

fn find(schema: &Json, id: i32) -> Option<(&Json, bool)> {
    if schema.get("type")?.as_str()? != "struct" {
        return None;
    }
    for field in schema.get("fields")?.as_array()? {
        if field.get("id").and_then(Json::as_i64) == Some(i64::from(id)) {
            return Some((field, false));
        }
        if let Some((child, _)) = find(&field["type"], id) {
            return Some((child, true));
        }
    }
    None
}

impl Column {
    pub(super) fn resolve(id: i32, schemas: &[Json]) -> ParseResult<Self> {
        let mut found = schemas.iter().filter_map(|schema| find(schema, id));
        let (first, nested) = found
            .next()
            .ok_or("Unknown equality field or field inside a list or map")?;
        let parse = |field: &Json| {
            Kind::parse(
                field["type"]
                    .as_str()
                    .ok_or("Equality keys must be primitive")?,
            )
        };
        let mut kind = parse(first)?;
        for (field, child) in found {
            if field["initial-default"] != first["initial-default"] || child != nested {
                return Err("Inconsistent equality key history".into());
            }
            kind = kind.merge(parse(field)?)?;
        }
        // A missing field uses the initial default. A present null, including
        // a null parent struct, never takes the default.
        let value = &first["initial-default"];
        let missing = match kind {
            _ if value.is_null() && (nested || first["required"] == false) => Some(Cell::Null),
            _ if nested => None,
            Kind::Int | Kind::Long => value.as_i64().map(|v| Cell::Number(v.into())),
            Kind::String => value
                .as_str()
                .map(|s| Cell::Binary(Bytes::copy_from_slice(s.as_bytes()))),
            Kind::Boolean => value.as_bool().map(Cell::Boolean),
            _ => None,
        };
        Ok(Self {
            id,
            kind,
            missing,
            identity: false,
        })
    }

    // Iceberg Java supplies identity columns from the partition even if
    // the physical column is absent. A conflicting stored value cannot
    // safely serve engines which project different sources.
    pub(super) fn bind_identity(
        &mut self,
        specs: &[Json],
        partition: &super::super::Partition,
    ) -> ParseResult<()> {
        use super::super::PartitionValue as V;
        let fields = specs
            .iter()
            .find(|spec| spec["spec-id"] == partition.spec_id)
            .and_then(|spec| spec["fields"].as_array());
        for field in fields.into_iter().flatten() {
            if field["transform"] != "identity" || field["source-id"] != self.id {
                continue;
            }
            let id = i32::try_from(
                field["field-id"]
                    .as_i64()
                    .ok_or("Invalid identity field ID")?,
            )?;
            let value = partition
                .values
                .get(&id)
                .ok_or("Missing identity partition value")?;
            let constant = match (self.kind, value) {
                (_, V::Null) => Cell::Null,
                (Kind::Boolean, V::Boolean(v)) => Cell::Boolean(*v),
                (Kind::Int | Kind::Long, V::Int(v)) | (Kind::Date, V::Date(v)) => {
                    Cell::Number((*v).into())
                }
                (Kind::Long, V::Long(v))
                | (Kind::Time, V::Time(v))
                | (Kind::Timestamp { nanos: false, .. }, V::Timestamp(v) | V::LocalTimestamp(v))
                | (
                    Kind::Timestamp { nanos: true, .. },
                    V::TimestampNs(v) | V::LocalTimestampNs(v),
                ) => Cell::Number((*v).into()),
                (Kind::String, V::String(v)) => self.bytes(v.as_bytes())?,
                (Kind::Binary, V::Bytes(v)) => self.bytes(v)?,
                (Kind::Fixed(n), V::Fixed(v)) if n == v.len() => self.bytes(v)?,
                (Kind::Uuid, V::Uuid(v)) => self.bytes(v.as_bytes())?,
                (Kind::Decimal(..), V::Decimal(v)) => self.bytes(&Vec::try_from(v)?)?,
                _ => return Err("Unexpected identity partition type".into()),
            };
            if self.conflicts(&constant) {
                return Err("Conflicting identity partitions".into());
            }
            self.identity = true;
            self.missing = Some(constant);
        }
        Ok(())
    }

    pub(super) fn conflicts(&self, value: &Cell) -> bool {
        self.identity && self.missing.as_ref() != Some(value)
    }

    pub(super) fn absent(&self, collecting: bool) -> ParseResult<Cell> {
        if collecting {
            return Err("Equality delete file is missing a declared column".into());
        }
        self.missing
            .clone()
            .ok_or_else(|| "Cannot resolve missing equality field or initial default".into())
    }

    pub(super) fn parquet(&self, desc: &ColumnDescriptor) -> ParseResult<()> {
        let ty = desc.physical_type();
        let converted = desc.converted_type();
        let logical = desc.logical_type_ref();
        let valid = match self.kind {
            Kind::Boolean => ty == P::BOOLEAN,
            Kind::Int | Kind::Long => {
                matches!((ty, converted), (P::INT32, C::NONE | C::INT_32))
                    || (self.kind == Kind::Long
                        && ty == P::INT64
                        && matches!(converted, C::NONE | C::INT_64)
                        && !matches!(logical, Some(L::Timestamp(_) | L::Time(_))))
            }
            Kind::Date => ty == P::INT32 && converted == C::DATE,
            Kind::Time => ty == P::INT64 && converted == C::TIME_MICROS,
            Kind::Timestamp { nanos, utc } => {
                ty == P::INT64
                    && match logical {
                        Some(L::Timestamp(t)) => {
                            t.is_adjusted_to_u_t_c == utc
                                && t.unit
                                    == if nanos {
                                        TimeUnit::NANOS
                                    } else {
                                        TimeUnit::MICROS
                                    }
                        }
                        None => converted == C::TIMESTAMP_MICROS && utc && !nanos,
                        _ => false,
                    }
            }
            Kind::String => ty == P::BYTE_ARRAY && converted == C::UTF8,
            Kind::Binary => ty == P::BYTE_ARRAY && converted == C::NONE && logical.is_none(),
            Kind::Fixed(n) => {
                ty == P::FIXED_LEN_BYTE_ARRAY
                    && desc.type_length() as usize == n
                    && logical.is_none()
            }
            Kind::Uuid => {
                ty == P::FIXED_LEN_BYTE_ARRAY
                    && desc.type_length() == 16
                    && matches!(logical, Some(L::Uuid))
            }
            Kind::Decimal(p, s) => {
                matches!(
                    ty,
                    P::INT32 | P::INT64 | P::FIXED_LEN_BYTE_ARRAY | P::BYTE_ARRAY
                ) && converted == C::DECIMAL
                    && desc.type_scale() == s
                    && (1..=p).contains(&desc.type_precision())
            }
        };
        if !valid {
            return Err("Parquet equality field type disagrees with table schema".into());
        }
        Ok(())
    }

    pub(super) fn bytes(&self, bytes: &[u8]) -> ParseResult<Cell> {
        if let Kind::Decimal(_, _) = self.kind {
            if bytes.is_empty() || bytes.len() > 16 {
                return Err("Invalid decimal equality value".into());
            }
            let mut signed = [if bytes[0] & 128 == 0 { 0 } else { 255 }; 16];
            signed[16 - bytes.len()..].copy_from_slice(bytes);
            return Ok(Cell::Number(i128::from_be_bytes(signed)));
        }
        if self.kind == Kind::String {
            std::str::from_utf8(bytes)?;
        }
        Ok(Cell::Binary(Bytes::copy_from_slice(bytes)))
    }

    pub(super) fn avro(&self, schema: &Schema, value: Option<&Value>) -> ParseResult<Cell> {
        let valid = matches!(
            (self.kind, schema),
            (Kind::Boolean, Schema::Boolean)
                | (Kind::Int | Kind::Long, Schema::Int)
                | (Kind::Long, Schema::Long)
                | (Kind::Binary, Schema::Bytes)
                | (Kind::String, Schema::String)
                | (Kind::Uuid, Schema::Uuid)
                | (Kind::Date, Schema::Date)
                | (Kind::Time, Schema::TimeMicros)
                | (
                    Kind::Timestamp { nanos: false, .. },
                    Schema::TimestampMicros | Schema::LocalTimestampMicros
                )
                | (
                    Kind::Timestamp { nanos: true, .. },
                    Schema::TimestampNanos | Schema::LocalTimestampNanos
                )
        ) || matches!((self.kind,schema),(Kind::Fixed(n),Schema::Fixed(f)) if f.size==n)
            || matches!((self.kind,schema),(Kind::Decimal(p,s),Schema::Decimal(d)) if d.scale==s as usize&&d.precision<=p as usize);
        if !valid {
            return Err("Avro equality field type disagrees with table schema".into());
        }
        Ok(match value {
            None | Some(Value::Null) => Cell::Null,
            Some(Value::Boolean(v)) => Cell::Boolean(*v),
            Some(Value::Int(v) | Value::Date(v)) => Cell::Number((*v).into()),
            Some(
                Value::Long(v)
                | Value::TimeMicros(v)
                | Value::TimestampMicros(v)
                | Value::LocalTimestampMicros(v)
                | Value::TimestampNanos(v)
                | Value::LocalTimestampNanos(v),
            ) => Cell::Number((*v).into()),
            Some(Value::String(v)) => self.bytes(v.as_bytes())?,
            Some(Value::Fixed(_, v) | Value::Bytes(v)) => self.bytes(v)?,
            Some(Value::Uuid(v)) => self.bytes(v.as_bytes())?,
            Some(Value::Decimal(v)) => self.bytes(&Vec::try_from(v)?)?,
            _ => return Err("Invalid Avro equality field".into()),
        })
    }
}
