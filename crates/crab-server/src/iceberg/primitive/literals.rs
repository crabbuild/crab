//! Iceberg single-value JSON literals. Parse decimals and times exactly,
//! so equality deletes and replacements agree with physical file values.

use super::{Cell, Kind};
use bytes::Bytes;
use crab_metadata::iceberg_avro::ParseResult;
use serde_json::Value;
use time::{Date, Time, format_description::parse_borrowed};

impl Kind {
    pub(in crate::iceberg) fn literal(self, value: &Value) -> ParseResult<Cell> {
        let text = || value.as_str().ok_or("Expected Iceberg string literal");
        let number = || value.as_i64().ok_or("Expected Iceberg integer literal");
        Ok(match self {
            Self::Boolean => {
                Cell::Boolean(value.as_bool().ok_or("Invalid Iceberg boolean literal")?)
            }
            Self::Int => Cell::Number(i32::try_from(number()?)?.into()),
            Self::Long => Cell::Number(number()?.into()),
            Self::Float | Self::Double => {
                let n = value
                    .as_f64()
                    .ok_or("Invalid Iceberg floating point literal")?;
                let n = if self == Self::Float {
                    f64::from(n as f32)
                } else {
                    n
                };
                if !n.is_finite() {
                    return Err("Iceberg floating point literal out of range".into());
                }
                Cell::float(n)
            }
            Self::String => Cell::Binary(Bytes::copy_from_slice(text()?.as_bytes())),
            Self::Binary | Self::Fixed(_) => {
                let (pairs, rest) = text()?.as_bytes().as_chunks::<2>();
                if !rest.is_empty() || matches!(self, Self::Fixed(n) if pairs.len() != n) {
                    return Err("Invalid Iceberg binary literal length".into());
                }
                let mut bytes = Vec::with_capacity(pairs.len());
                for pair in pairs {
                    if !pair.iter().all(u8::is_ascii_hexdigit) {
                        return Err("Invalid Iceberg hexadecimal literal".into());
                    }
                    bytes.push(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?);
                }
                Cell::Binary(bytes.into())
            }
            Self::Uuid => {
                let literal = text()?;
                let id = uuid::Uuid::parse_str(literal)?;
                if id.to_string() != literal {
                    return Err("Invalid Iceberg UUID literal".into());
                }
                Cell::Binary(Bytes::copy_from_slice(id.as_bytes()))
            }
            Self::Decimal(precision, scale) => {
                let literal = text()?;
                let magnitude = literal.strip_prefix('-').unwrap_or(literal);
                let (whole, part) = magnitude.split_once('.').unwrap_or((magnitude, ""));
                if whole.is_empty()
                    || part.len() != scale as usize
                    || (scale == 0 && magnitude.contains('.'))
                    || !whole
                        .bytes()
                        .chain(part.bytes())
                        .all(|b| b.is_ascii_digit())
                {
                    return Err("Invalid Iceberg decimal literal or scale".into());
                }
                let n = literal.replace('.', "").parse::<i128>()?;
                if n.unsigned_abs() >= 10_u128.pow(precision as u32) {
                    return Err("Iceberg decimal literal exceeds precision".into());
                }
                Cell::Number(n)
            }
            Self::Date => Cell::Number(
                (date(text()?)? - time::OffsetDateTime::UNIX_EPOCH.date())
                    .whole_days()
                    .into(),
            ),
            Self::Time => {
                Cell::Number((clock(text()?, false)? - Time::MIDNIGHT).whole_microseconds())
            }
            Self::Timestamp { utc, nanos } => {
                let mut text = text()?;
                if utc {
                    text = text
                        .strip_suffix("+00:00")
                        .ok_or("Iceberg timestamp requires a UTC offset")?;
                }
                let (day, tod) = text.split_once('T').ok_or("Invalid Iceberg timestamp")?;
                let instant = date(day)?
                    .with_time(clock(tod, nanos)?)
                    .assume_utc()
                    .unix_timestamp_nanos();
                Cell::Number(i64::try_from(if nanos { instant } else { instant / 1000 })?.into())
            }
        })
    }
}

fn date(s: &str) -> ParseResult<Date> {
    Ok(Date::parse(
        s,
        &parse_borrowed::<2>("[year]-[month]-[day]")?,
    )?)
}

fn clock(s: &str, nanos: bool) -> ParseResult<Time> {
    let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
    let mut result = Time::parse(whole, &parse_borrowed::<2>("[hour]:[minute]:[second]")?)?;
    if fraction.len() > if nanos { 9 } else { 6 }
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || s.ends_with('.')
    {
        return Err("Invalid Iceberg fractional seconds".into());
    }
    if !fraction.is_empty() {
        result = result
            .replace_nanosecond(fraction.parse::<u32>()? * 10_u32.pow(9 - fraction.len() as u32))?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn single_value_json_projects_without_rounding_or_zone_conversion() {
        for (ty, value, want) in [
            (
                "decimal(38,2)",
                "-12345678901234567890.01",
                -1234567890123456789001_i128,
            ),
            ("date", "1969-12-31", -1),
            ("time", "01:02:03.000004", 3723000004),
            ("timestamp", "1969-12-31T23:59:59.999999", -1),
            ("timestamptz_ns", "1970-01-01T00:00:00.000000009+00:00", 9),
        ] {
            assert_eq!(
                Kind::parse(ty).unwrap().literal(&json!(value)).unwrap(),
                Cell::Number(want)
            );
        }
        assert_eq!(
            Kind::parse("fixed[2]")
                .unwrap()
                .literal(&json!("00ff"))
                .unwrap(),
            Cell::Binary(Bytes::from_static(&[0, 255]))
        );
        for (ty, value) in [
            ("decimal(4,2)", "100.00"),
            ("decimal(4,2)", "1.000"),
            ("timestamp", "1970-01-01T00:00:00+00:00"),
            ("timestamp", "1970-01-01T00:00:00.000000001"),
            ("timestamptz", "1970-01-01T00:00:00"),
            ("timestamp_ns", "9999-01-01T00:00:00"),
            ("fixed[2]", "00"),
        ] {
            assert!(
                Kind::parse(ty).unwrap().literal(&json!(value)).is_err(),
                "{ty} {value}"
            );
        }
    }
}
