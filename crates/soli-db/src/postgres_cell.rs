//! One cell of a row whose columns are not known in advance.
//!
//! A raw query or an aggregate can return any expression, so there is no
//! schema to read the cell by: the type is the one the server names. The
//! driver hands over the value in that type's binary form and refuses to read
//! it as another one, a `String` included.

use std::fmt::Write;

use chrono::{Days, NaiveDate};
use postgres::types::{FromSql, Kind, Type};
use serde_json::{json, Value};

type DecodeError = Box<dyn std::error::Error + Sync + Send>;

const MICROS_PER_DAY: i64 = 86_400_000_000;

/// Read cell `index` of `row`. Text stays text. A type with no Soli value is an
/// error that names the column: a null would read as an empty column.
pub(crate) fn read(row: &postgres::Row, index: usize) -> Result<Value, String> {
    row.try_get::<_, PgCell>(index)
        .map(|cell| cell.0)
        .map_err(|error| {
            let column = &row.columns()[index];
            // The driver's own message counts columns; its cause says why.
            let cause = std::error::Error::source(&error)
                .map(ToString::to_string)
                .unwrap_or_else(|| error.to_string());
            format!("column `{}`: {cause}", column.name())
        })
}

/// Whether a column of this type holds text, a domain over one included.
pub(crate) fn is_text(ty: &Type) -> bool {
    match ty.kind() {
        Kind::Domain(inner) => is_text(inner),
        _ => <String as FromSql>::accepts(ty),
    }
}

struct PgCell(Value);

impl<'a> FromSql<'a> for PgCell {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, DecodeError> {
        decode(ty, raw).map(PgCell)
    }

    fn from_sql_null(_: &Type) -> Result<Self, DecodeError> {
        Ok(PgCell(Value::Null))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

fn decode(ty: &Type, raw: &[u8]) -> Result<Value, DecodeError> {
    match ty.kind() {
        Kind::Domain(inner) => return decode(inner, raw),
        Kind::Enum(_) => return Ok(json!(std::str::from_utf8(raw)?)),
        Kind::Array(_) => {
            let items = Vec::<PgCell>::from_sql(ty, raw)?;
            return Ok(Value::Array(items.into_iter().map(|cell| cell.0).collect()));
        }
        _ => {}
    }
    Ok(match *ty {
        Type::BOOL => json!(bool::from_sql(ty, raw)?),
        Type::INT2 => json!(i16::from_sql(ty, raw)?),
        Type::INT4 => json!(i32::from_sql(ty, raw)?),
        Type::INT8 => json!(i64::from_sql(ty, raw)?),
        Type::OID => json!(u32::from_sql(ty, raw)?),
        // Through its shortest text: 0.1 widened to eight bytes is
        // 0.10000000149011612.
        Type::FLOAT4 => float(&f32::from_sql(ty, raw)?.to_string()),
        Type::FLOAT8 => float(&f64::from_sql(ty, raw)?.to_string()),
        Type::NUMERIC => super::raw_cell(Some(numeric_text(raw)?)),
        Type::JSON | Type::JSONB => Value::from_sql(ty, raw)?,
        Type::UUID => json!(uuid::Uuid::from_slice(raw)?.to_string()),
        Type::DATE => json!(date_text(i32::from_sql(&Type::INT4, raw)?)?),
        Type::TIME => json!(clock_text(i64::from_sql(&Type::INT8, raw)?)),
        Type::TIMESTAMP => json!(timestamp_text(i64::from_sql(&Type::INT8, raw)?, "")?),
        Type::TIMESTAMPTZ => json!(timestamp_text(i64::from_sql(&Type::INT8, raw)?, "+00:00")?),
        Type::INET | Type::CIDR => json!(network_text(raw)?),
        Type::BYTEA => json!(bytea_text(raw)?),
        Type::XML => json!(std::str::from_utf8(raw)?),
        // What a function that returns nothing answers (`pg_sleep`).
        Type::VOID => Value::Null,
        _ if <String as FromSql>::accepts(ty) => json!(String::from_sql(ty, raw)?),
        _ => {
            return Err(format!(
                "a value of type {0} cannot be read; convert it in the SQL, for example \
                 with ::text",
                ty.name()
            )
            .into())
        }
    })
}

/// A float from its text. JSON has no NaN and no infinity: they are the text
/// Postgres writes them as.
fn float(text: &str) -> Value {
    match text {
        "inf" => json!("Infinity"),
        "-inf" => json!("-Infinity"),
        _ => match text.parse::<f64>() {
            Ok(float) if float.is_finite() => json!(float),
            _ => json!(text),
        },
    }
}

/// `numeric` in decimal: a digit count, the weight of the first digit, a sign
/// and a display scale, then the digits in base 10000.
fn numeric_text(raw: &[u8]) -> Result<String, DecodeError> {
    let field = |index: usize| -> Result<u16, DecodeError> {
        raw.get(index * 2..index * 2 + 2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .ok_or_else(|| "a numeric value was cut short".into())
    };
    let count = i32::from(field(0)?);
    let weight = i32::from(field(1)? as i16);
    let mut out = match field(2)? {
        0x0000 => String::new(),
        0x4000 => "-".to_string(),
        0xC000 => return Ok("NaN".to_string()),
        0xD000 => return Ok("Infinity".to_string()),
        0xF000 => return Ok("-Infinity".to_string()),
        sign => return Err(format!("a numeric value has the unknown sign {sign:#x}").into()),
    };
    let scale = usize::from(field(3)?);
    // The digit for 10000^power, zero where none is stored.
    let digit = |power: i32| -> Result<u16, DecodeError> {
        match weight - power {
            index if (0..count).contains(&index) => field(4 + index as usize),
            _ => Ok(0),
        }
    };

    let highest = weight.max(0);
    write!(out, "{}", digit(highest)?)?;
    for power in (0..highest).rev() {
        write!(out, "{:04}", digit(power)?)?;
    }
    if scale > 0 {
        let mut fraction = String::with_capacity(scale + 3);
        let mut power = -1;
        while fraction.len() < scale {
            write!(fraction, "{:04}", digit(power)?)?;
            power -= 1;
        }
        fraction.truncate(scale);
        out.push('.');
        out.push_str(&fraction);
    }
    Ok(out)
}

/// A date from its number of days after 2000-01-01.
fn date_text(days: i32) -> Result<String, DecodeError> {
    match days {
        i32::MAX => return Ok("infinity".to_string()),
        i32::MIN => return Ok("-infinity".to_string()),
        _ => {}
    }
    let distance = Days::new(u64::from(days.unsigned_abs()));
    NaiveDate::from_ymd_opt(2000, 1, 1)
        .and_then(|epoch| {
            if days < 0 {
                epoch.checked_sub_days(distance)
            } else {
                epoch.checked_add_days(distance)
            }
        })
        .map(|date| date.to_string())
        .ok_or_else(|| "a date is out of range".into())
}

/// A time of day, with the fraction Postgres prints: no trailing zero.
fn clock_text(micros: i64) -> String {
    let (seconds, fraction) = (micros / 1_000_000, micros % 1_000_000);
    let mut out = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if fraction != 0 {
        out.push('.');
        out.push_str(format!("{fraction:06}").trim_end_matches('0'));
    }
    out
}

/// The RFC 3339 form a model's timestamp columns read as.
fn timestamp_text(micros: i64, offset: &str) -> Result<String, DecodeError> {
    match micros {
        i64::MAX => return Ok("infinity".to_string()),
        i64::MIN => return Ok("-infinity".to_string()),
        _ => {}
    }
    let date = date_text(i32::try_from(micros.div_euclid(MICROS_PER_DAY))?)?;
    let clock = clock_text(micros.rem_euclid(MICROS_PER_DAY));
    Ok(format!("{date}T{clock}{offset}"))
}

/// `inet` and `cidr`: family, prefix length, a flag for `cidr`, the address
/// length, then the address.
fn network_text(raw: &[u8]) -> Result<String, DecodeError> {
    let [_family, prefix, is_cidr, _length, address @ ..] = raw else {
        return Err("a network address was cut short".into());
    };
    let (address, whole): (std::net::IpAddr, u8) = if let Ok(v4) = <[u8; 4]>::try_from(address) {
        (v4.into(), 32)
    } else {
        (<[u8; 16]>::try_from(address)?.into(), 128)
    };
    // Postgres leaves the prefix out of an `inet` that is one host.
    if *is_cidr == 0 && *prefix == whole {
        return Ok(address.to_string());
    }
    Ok(format!("{address}/{prefix}"))
}

/// The `\x…` form `bytea` prints as.
fn bytea_text(raw: &[u8]) -> Result<String, DecodeError> {
    let mut out = String::with_capacity(2 + raw.len() * 2);
    out.push_str("\\x");
    for byte in raw {
        write!(out, "{byte:02x}")?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), DecodeError>;

    /// `numeric` in its binary form.
    fn numeric(weight: i16, sign: u16, scale: u16, digits: &[u16]) -> Vec<u8> {
        let head = [digits.len() as u16, weight as u16, sign, scale];
        head.iter()
            .chain(digits)
            .flat_map(|field| field.to_be_bytes())
            .collect()
    }

    #[test]
    fn numeric_is_read_from_its_base_10000_digits() -> TestResult {
        for (raw, text) in [
            (numeric(0, 0, 2, &[19, 9000]), "19.90"),
            (numeric(0, 0x4000, 2, &[19, 9000]), "-19.90"),
            (numeric(0, 0, 0, &[]), "0"),
            (numeric(0, 0, 2, &[]), "0.00"),
            // Whole groups of zeros are not stored.
            (numeric(2, 0, 0, &[1]), "100000000"),
            (numeric(1, 0, 0, &[1, 7]), "10007"),
            (numeric(-2, 0, 8, &[12]), "0.00000012"),
            (numeric(0, 0xC000, 0, &[]), "NaN"),
            (numeric(0, 0xF000, 0, &[]), "-Infinity"),
        ] {
            assert_eq!(numeric_text(&raw)?, text);
        }
        assert!(numeric_text(&[0, 1, 0, 0, 0, 0, 0, 0]).is_err());
        Ok(())
    }

    #[test]
    fn times_are_read_from_microseconds_after_2000() -> TestResult {
        assert_eq!(timestamp_text(0, "")?, "2000-01-01T00:00:00");
        assert_eq!(
            timestamp_text(-1, "+00:00")?,
            "1999-12-31T23:59:59.999999+00:00"
        );
        assert_eq!(timestamp_text(500_000, "")?, "2000-01-01T00:00:00.5");
        assert_eq!(timestamp_text(i64::MAX, "")?, "infinity");
        assert_eq!(date_text(-1)?, "1999-12-31");
        assert_eq!(clock_text(MICROS_PER_DAY), "24:00:00");
        Ok(())
    }

    #[test]
    fn a_type_with_no_soli_value_is_an_error() {
        let refused = decode(&Type::TS_VECTOR, &[]).map_err(|error| error.to_string());
        assert!(refused.is_err_and(|message| message.contains("tsvector")));
    }
}
