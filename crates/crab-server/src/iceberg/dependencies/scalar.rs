//! Shared Iceberg primitive conversions for equality and rewrite projections.

mod literals;

use apache_avro::{Schema, types::Value};
use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;
use parquet::{
    basic::{ConvertedType as C, LogicalType as L, TimeUnit, Type as P},
    column::reader::{ColumnReader, ColumnReaderImpl},
    data_type::DataType,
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
    pub(super) fn digest(&self, hash: &mut blake3::Hasher) {
        match self {
            Cell::Null => hash.update(&[0]),
            Cell::Boolean(v) => hash.update(&[1, u8::from(*v)]),
            Cell::Number(n) => hash.update(&[2]).update(&n.to_le_bytes()),
            Cell::Binary(b) => hash
                .update(&[3])
                .update(&(b.len() as u64).to_le_bytes())
                .update(b),
        };
    }

    fn float(value: f64) -> Self {
        Self::Number(
            if value.is_nan() {
                f64::NAN.to_bits()
            } else {
                value.to_bits()
            }
            .into(),
        )
    }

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
    Float,
    Double,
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
            "float" => Self::Float,
            "double" => Self::Double,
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
            _ => return Err("Unsupported Iceberg scalar type".into()),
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

#[derive(Clone)]
pub(super) struct Column {
    pub id: i32,
    kind: Kind,
    missing: Option<Cell>,
    identity: bool,
    required: bool,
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
        if matches!(kind, Kind::Float | Kind::Double) {
            return Err("Floating point equality keys are not allowed".into());
        }
        for (field, child) in found {
            if field["initial-default"] != first["initial-default"] || child != nested {
                return Err("Inconsistent equality key history".into());
            }
            kind = kind.merge(parse(field)?)?;
        }
        Self::from_field(id, first, kind, nested)
    }

    pub(super) fn projected(id: i32, field: &Json) -> ParseResult<Option<Self>> {
        let Some(name) = field["type"].as_str() else {
            return Ok(None);
        };
        if matches!(name, "variant" | "unknown" | "geometry" | "geography")
            || name.starts_with("geometry(")
            || name.starts_with("geography(")
        {
            return Ok(None);
        }
        Self::from_field(id, field, Kind::parse(name)?, false).map(Some)
    }

    fn from_field(id: i32, first: &Json, kind: Kind, nested: bool) -> ParseResult<Self> {
        // A missing field uses the initial default. A present null, including
        // a null parent struct, never takes the default.
        let value = &first["initial-default"];
        let missing = if value.is_null() {
            (nested || first["required"] == false).then_some(Cell::Null)
        } else if nested {
            None
        } else {
            Some(kind.literal(value)?)
        };
        Ok(Self {
            id,
            kind,
            missing,
            identity: false,
            required: first["required"] == true,
        })
    }

    // Iceberg Java supplies identity columns from the partition even if
    // the physical column is absent. A conflicting stored value cannot
    // safely serve engines which project different sources.
    pub(super) fn bind_identity(
        &mut self,
        specs: &[Json],
        partition: &super::Partition,
    ) -> ParseResult<()> {
        use super::PartitionValue as V;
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
                (Kind::Float | Kind::Double, V::Float(v)) => Cell::float(f32::from_bits(*v).into()),
                (Kind::Double, V::Double(v)) => Cell::float(f64::from_bits(*v)),
                (Kind::Timestamp { utc: false, .. }, V::Date(v)) => self.int32(*v)?,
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

    pub(super) fn missing_value(&self, new_file: bool) -> ParseResult<Cell> {
        let value = self.absent(false)?;
        if new_file && !self.identity && value != Cell::Null {
            return Err("A rewritten file must materialize an Iceberg initial default".into());
        }
        Ok(value)
    }

    pub(super) fn absent(&self, collecting: bool) -> ParseResult<Cell> {
        if collecting {
            return Err("Equality delete file is missing a declared column".into());
        }
        self.missing
            .clone()
            .ok_or_else(|| "Cannot resolve missing Iceberg field or initial default".into())
    }

    pub(super) fn parquet(&self, desc: &ColumnDescriptor) -> ParseResult<()> {
        let ty = desc.physical_type();
        let converted = desc.converted_type();
        let logical = desc.logical_type_ref();
        let valid = match self.kind {
            Kind::Boolean => ty == P::BOOLEAN,
            Kind::Float | Kind::Double => {
                ty == P::FLOAT || (self.kind == Kind::Double && ty == P::DOUBLE)
            }
            Kind::Int | Kind::Long => {
                matches!((ty, converted), (P::INT32, C::NONE | C::INT_32))
                    || (self.kind == Kind::Long
                        && ty == P::INT64
                        && matches!(converted, C::NONE | C::INT_64)
                        && !matches!(logical, Some(L::Timestamp(_) | L::Time(_))))
            }
            Kind::Date => ty == P::INT32 && converted == C::DATE,
            Kind::Time => ty == P::INT64 && converted == C::TIME_MICROS,
            Kind::Timestamp { utc: false, .. } if ty == P::INT32 => converted == C::DATE,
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
            return Err("Parquet scalar field type disagrees with table schema".into());
        }
        Ok(())
    }

    fn int32(&self, value: i32) -> ParseResult<Cell> {
        if let Kind::Timestamp { nanos, utc: false } = self.kind {
            let units_per_day = if nanos {
                86_400_000_000_000
            } else {
                86_400_000_000
            };
            let instant = i64::from(value)
                .checked_mul(units_per_day)
                .ok_or("Iceberg date promotion overflows timestamp")?;
            return Ok(Cell::Number(instant.into()));
        }
        Ok(Cell::Number(value.into()))
    }

    pub(super) fn digest(&self, cell: &Cell, row: &mut blake3::Hasher) -> ParseResult<()> {
        if self.conflicts(cell) || (self.required && cell == &Cell::Null) {
            return Err("Iceberg rewrite value conflicts with identity or required field".into());
        }
        cell.digest(row);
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
                | (Kind::Float | Kind::Double, Schema::Float)
                | (Kind::Double, Schema::Double)
                | (Kind::Timestamp { utc: false, .. }, Schema::Date)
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
        ) || matches!((self.kind, schema), (Kind::Fixed(n), Schema::Fixed(f)) if f.size == n)
            || matches!((self.kind, schema), (Kind::Decimal(p, s), Schema::Decimal(d)) if d.scale == s as usize && d.precision <= p as usize);
        if !valid {
            return Err("Avro scalar field type disagrees with table schema".into());
        }
        Ok(match value {
            None | Some(Value::Null) => Cell::Null,
            Some(Value::Boolean(v)) => Cell::Boolean(*v),
            Some(Value::Int(v) | Value::Date(v)) => self.int32(*v)?,
            Some(Value::Float(v)) => Cell::float((*v).into()),
            Some(Value::Double(v)) => Cell::float(*v),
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
            _ => return Err("Invalid Avro scalar field".into()),
        })
    }
}

pub(super) fn unpack<'a>(
    mut schema: &'a Schema,
    mut value: Option<&'a Value>,
) -> ParseResult<(&'a Schema, Option<&'a Value>)> {
    if let Schema::Union(union) = schema {
        let mut types = union
            .variants()
            .iter()
            .filter(|s| !matches!(s, Schema::Null));
        schema = types.next().ok_or("Invalid Avro scalar type")?;
        if types.next().is_some() {
            return Err("Ambiguous Avro scalar union".into());
        }
        if let Some(Value::Union(_, inner)) = value {
            value = Some(inner.as_ref());
        }
    }
    Ok((schema, value))
}

pub(super) fn read(
    reader: &mut ColumnReader,
    field: &Column,
    level: i16,
    size: usize,
    budget: &mut u64,
) -> ParseResult<Vec<Cell>> {
    use ColumnReader::*;
    match reader {
        BoolColumnReader(r) => values(r, level, size, budget, |v| Ok(Cell::Boolean(v))),
        Int32ColumnReader(r) => values(r, level, size, budget, |v| field.int32(v)),
        FloatColumnReader(r) => values(r, level, size, budget, |v| Ok(Cell::float(v.into()))),
        DoubleColumnReader(r) => values(r, level, size, budget, |v| Ok(Cell::float(v))),
        Int64ColumnReader(r) => values(r, level, size, budget, |v| Ok(Cell::Number(v.into()))),
        ByteArrayColumnReader(r) => values(r, level, size, budget, |v| field.bytes(v.data())),
        FixedLenByteArrayColumnReader(r) => {
            values(r, level, size, budget, |v| field.bytes(v.data()))
        }
        _ => Err("Invalid Parquet scalar field".into()),
    }
}

fn values<T: DataType>(
    reader: &mut ColumnReaderImpl<T>,
    level: i16,
    size: usize,
    budget: &mut u64,
    convert: impl Fn(T::T) -> ParseResult<Cell>,
) -> ParseResult<Vec<Cell>> {
    let mut levels = Vec::new();
    let mut values = Vec::new();
    let (records, _, _) = reader.read_records(size.max(1), Some(&mut levels), None, &mut values)?;
    if records != size || (level > 0 && levels.len() != size) {
        return Err("Incorrect Parquet scalar row count".into());
    }
    let mut values = values.into_iter();
    let mut output = Vec::with_capacity(size);
    if level == 0 {
        levels.resize(size, 0);
    }
    for definition in levels {
        let cell = if definition != level {
            if !(0..level).contains(&definition) {
                return Err("Invalid Parquet definition level".into());
            }
            Cell::Null
        } else {
            convert(values.next().ok_or("Missing Parquet scalar value")?)?
        };
        *budget = budget
            .checked_sub(cell.weight())
            .ok_or("Iceberg scalar batch exceeds memory budget")?;
        output.push(cell);
    }
    if values.next().is_some() {
        return Err("Excess Parquet scalar values".into());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn projection_distinguishes_a_stored_null_from_an_absent_field() {
        let field = json!({"type":"long", "required":false, "initial-default":7,"write-default":9});
        let column = Column::projected(1, &field).unwrap().unwrap();
        assert_eq!(column.missing_value(false).unwrap(), Cell::Number(7));
        assert_eq!(
            column.avro(&Schema::Long, Some(&Value::Null)).unwrap(),
            Cell::Null
        );
        assert!(column.missing_value(true).is_err());
    }

    #[test]
    fn date_promotion_requires_representable_local_midnight() {
        let project = |name: &str, days: i32| {
            let field = json!({"type":name,"required":true});
            Column::projected(1, &field)?
                .unwrap()
                .avro(&Schema::Date, Some(&Value::Date(days)))
        };
        assert_eq!(
            project("timestamp", -1).unwrap(),
            Cell::Number(-86_400_000_000)
        );
        assert_eq!(
            project("timestamp_ns", 1).unwrap(),
            Cell::Number(86_400_000_000_000)
        );
        assert!(project("timestamp_ns", i32::MAX).is_err());
        assert!(project("timestamptz", 1).is_err());
    }
}
