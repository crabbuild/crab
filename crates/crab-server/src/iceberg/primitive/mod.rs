//! Iceberg primitive values shared by schema validation and file projection.

mod literals;

use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Cell {
    Null,
    Boolean(bool),
    Number(i128),
    Binary(Bytes),
}

impl Cell {
    pub(super) fn float(value: f64) -> Self {
        Self::Number(
            if value.is_nan() {
                f64::NAN.to_bits()
            } else {
                value.to_bits()
            }
            .into(),
        )
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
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
    pub(super) fn null_defaults_only(name: &str) -> bool {
        matches!(name, "variant" | "unknown" | "geometry" | "geography")
            || name.starts_with("geometry(")
            || name.starts_with("geography(")
    }

    pub(super) fn parse(name: &str) -> ParseResult<Self> {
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
                let n = size.trim().parse::<i32>()?;
                if n <= 0 {
                    return Err("Invalid Iceberg fixed length".into());
                }
                Self::Fixed(n as usize)
            }
            _ if let Some((p, s)) = name
                .strip_prefix("decimal(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.split_once(',')) =>
            {
                let (precision, scale) = (p.trim().parse::<i32>()?, s.trim().parse::<i32>()?);
                if !(1..=38).contains(&precision) || !(0..=precision).contains(&scale) {
                    return Err("Invalid Iceberg decimal type".into());
                }
                Self::Decimal(precision, scale)
            }
            _ => return Err("Unsupported Iceberg scalar type".into()),
        })
    }

    pub(super) fn int32(self, value: i32) -> ParseResult<Cell> {
        if let Kind::Timestamp { nanos, utc: false } = self {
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

    pub(super) fn preserves(self, value: &Cell, to: Self, next: &Cell) -> bool {
        if let (Self::Date, Self::Timestamp { .. }, Cell::Number(days)) = (self, to, value) {
            return i32::try_from(*days)
                .ok()
                .and_then(|days| to.int32(days).ok())
                .as_ref()
                == Some(next);
        }
        value == next
    }

    pub(super) fn promotes_to(self, other: Self, version: u8) -> bool {
        match (self, other) {
            (Self::Int, Self::Long) | (Self::Float, Self::Double) => true,
            (Self::Decimal(a, s), Self::Decimal(b, t)) => s == t && a <= b,
            (Self::Date, Self::Timestamp { utc: false, .. }) => version >= 3,
            _ => self == other,
        }
    }
}
