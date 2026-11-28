use std::error::Error;
use std::net::{Ipv4Addr, Ipv6Addr};

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use queryn_core::CellValue;
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, Kind, Type};
use uuid::Uuid;

/// Fallback raw value reader so uncommon or custom Postgres types never crash the grid.
struct RawFallback(Option<Vec<u8>>);

impl<'a> FromSql<'a> for RawFallback {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        Ok(Self(Some(raw.to_vec())))
    }

    fn from_sql_null(_ty: &Type) -> Result<Self, Box<dyn Error + Sync + Send>> {
        Ok(Self(None))
    }

    fn accepts(_ty: &Type) -> bool {
        true
    }
}

/// Lossless arbitrary-precision PostgreSQL `NUMERIC` decoder (supports >28 digits, `NaN`,
/// `Infinity`, and `-Infinity`) directly from Postgres binary wire format.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PgNumericText(String);

impl<'a> FromSql<'a> for PgNumericText {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_numeric_binary(raw).map(Self)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
}

/// PostgreSQL `TIMETZ` binary decoder (8-byte microsecond time + 4-byte tz offset in seconds).
struct PgTimeTz(String);

impl<'a> FromSql<'a> for PgTimeTz {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_timetz_binary(raw).map(Self)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::TIMETZ
    }
}

/// PostgreSQL `INTERVAL` binary decoder (8-byte microseconds + 4-byte days + 4-byte months).
struct PgInterval(String);

impl<'a> FromSql<'a> for PgInterval {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_interval_binary(raw).map(Self)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::INTERVAL
    }
}

/// PostgreSQL `MONEY` binary decoder (8-byte signed integer of minor currency units).
struct PgMoney(String);

impl<'a> FromSql<'a> for PgMoney {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_money_binary(raw).map(Self)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::MONEY
    }
}

/// PostgreSQL `INET` / `CIDR` binary decoder.
struct PgInet(String);

impl<'a> FromSql<'a> for PgInet {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_inet_binary(raw).map(Self)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::INET || *ty == Type::CIDR
    }
}

/// PostgreSQL `MACADDR` / `MACADDR8` binary decoder.
struct PgMacAddr(String);

impl<'a> FromSql<'a> for PgMacAddr {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        if raw.len() != 6 && raw.len() != 8 {
            return Err("invalid macaddr length".into());
        }
        let formatted = raw
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":");
        Ok(Self(formatted))
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::MACADDR || *ty == Type::MACADDR8
    }
}

/// PostgreSQL range binary decoder (`int4range`, `int8range`, `numrange`, `tsrange`, `tstzrange`, `daterange`).
struct PgRangeText(String);

impl<'a> FromSql<'a> for PgRangeText {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_range_binary(ty, raw).map(Self)
    }

    fn accepts(ty: &Type) -> bool {
        matches!(ty.kind(), Kind::Range(_))
    }
}

/// Generic PostgreSQL binary array decoder for element types like enums, inet, custom types.
struct PgGenericArrayText(String);

impl<'a> FromSql<'a> for PgGenericArrayText {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_array_binary(ty, raw).map(Self)
    }

    fn accepts(ty: &Type) -> bool {
        matches!(ty.kind(), Kind::Array(_))
    }
}

/// Convert all columns of a `tokio_postgres::Row` into typed [`CellValue`]s.
pub fn row_to_cells(row: &Row) -> Vec<CellValue> {
    let mut cells = Vec::with_capacity(row.len());
    for (idx, col) in row.columns().iter().enumerate() {
        cells.push(decode_cell(row, idx, col.type_()));
    }
    cells
}

/// Decode a typed optional column. Only a genuine SQL `NULL` (`Ok(None)`) returns
/// [`CellValue::Null`]; any decode error falls back to [`decode_fallback`] so data is never
/// silently coerced to `NULL`.
fn decode_opt<'a, T, F>(row: &'a Row, idx: usize, ty: &Type, map: F) -> CellValue
where
    T: FromSql<'a>,
    F: FnOnce(T) -> CellValue,
{
    match row.try_get::<_, Option<T>>(idx) {
        Ok(Some(v)) => map(v),
        Ok(None) => CellValue::Null,
        Err(_) => decode_fallback(row, idx, ty),
    }
}

fn decode_cell(row: &Row, idx: usize, ty: &Type) -> CellValue {
    // Unwrap domain types to decode using their underlying base type.
    if let Kind::Domain(inner) = ty.kind() {
        return decode_cell(row, idx, inner);
    }

    match *ty {
        Type::BOOL => decode_opt::<bool, _>(row, idx, ty, CellValue::Bool),
        Type::INT2 => decode_opt::<i16, _>(row, idx, ty, |v| CellValue::Int(i64::from(v))),
        Type::INT4 => decode_opt::<i32, _>(row, idx, ty, |v| CellValue::Int(i64::from(v))),
        Type::INT8 => decode_opt::<i64, _>(row, idx, ty, CellValue::Int),
        Type::OID => decode_opt::<u32, _>(row, idx, ty, |v| CellValue::Int(i64::from(v))),
        Type::FLOAT4 => decode_opt::<f32, _>(row, idx, ty, |v| CellValue::Float(f64::from(v))),
        Type::FLOAT8 => decode_opt::<f64, _>(row, idx, ty, CellValue::Float),
        Type::NUMERIC => decode_opt::<PgNumericText, _>(row, idx, ty, |n| CellValue::Numeric(n.0)),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
            decode_opt::<String, _>(row, idx, ty, CellValue::Text)
        }
        Type::UUID => decode_opt::<Uuid, _>(row, idx, ty, |u| CellValue::Text(u.to_string())),
        Type::JSON | Type::JSONB => {
            decode_opt::<serde_json::Value, _>(row, idx, ty, |v| CellValue::Json(v.to_string()))
        }
        Type::TIMESTAMP => decode_opt::<NaiveDateTime, _>(row, idx, ty, |dt| {
            CellValue::Text(dt.format("%Y-%m-%d %H:%M:%S%.f").to_string())
        }),
        Type::TIMESTAMPTZ => {
            decode_opt::<DateTime<Utc>, _>(row, idx, ty, |dt| CellValue::Text(dt.to_rfc3339()))
        }
        Type::DATE => decode_opt::<NaiveDate, _>(row, idx, ty, |d| CellValue::Text(d.to_string())),
        Type::TIME => decode_opt::<NaiveTime, _>(row, idx, ty, |t| CellValue::Text(t.to_string())),
        Type::TIMETZ => decode_opt::<PgTimeTz, _>(row, idx, ty, |t| CellValue::Text(t.0)),
        Type::INTERVAL => decode_opt::<PgInterval, _>(row, idx, ty, |v| CellValue::Text(v.0)),
        Type::MONEY => decode_opt::<PgMoney, _>(row, idx, ty, |v| CellValue::Text(v.0)),
        Type::INET | Type::CIDR => decode_opt::<PgInet, _>(row, idx, ty, |v| CellValue::Text(v.0)),
        Type::MACADDR | Type::MACADDR8 => {
            decode_opt::<PgMacAddr, _>(row, idx, ty, |v| CellValue::Text(v.0))
        }
        Type::BYTEA => decode_opt::<Vec<u8>, _>(row, idx, ty, CellValue::Bytes),
        Type::TEXT_ARRAY | Type::VARCHAR_ARRAY | Type::NAME_ARRAY => {
            decode_opt::<Vec<Option<String>>, _>(row, idx, ty, |arr| format_array(arr, |s| s))
        }
        Type::INT2_ARRAY => {
            decode_opt::<Vec<Option<i16>>, _>(row, idx, ty, |arr| {
                format_array(arr, |n| n.to_string())
            })
        }
        Type::INT4_ARRAY => {
            decode_opt::<Vec<Option<i32>>, _>(row, idx, ty, |arr| {
                format_array(arr, |n| n.to_string())
            })
        }
        Type::INT8_ARRAY => {
            decode_opt::<Vec<Option<i64>>, _>(row, idx, ty, |arr| {
                format_array(arr, |n| n.to_string())
            })
        }
        Type::BOOL_ARRAY => {
            decode_opt::<Vec<Option<bool>>, _>(row, idx, ty, |arr| {
                format_array(arr, |b| b.to_string())
            })
        }
        Type::FLOAT4_ARRAY => {
            decode_opt::<Vec<Option<f32>>, _>(row, idx, ty, |arr| {
                format_array(arr, |f| f.to_string())
            })
        }
        Type::FLOAT8_ARRAY => {
            decode_opt::<Vec<Option<f64>>, _>(row, idx, ty, |arr| {
                format_array(arr, |f| f.to_string())
            })
        }
        Type::UUID_ARRAY => {
            decode_opt::<Vec<Option<Uuid>>, _>(row, idx, ty, |arr| {
                format_array(arr, |u| u.to_string())
            })
        }
        Type::NUMERIC_ARRAY => {
            decode_opt::<Vec<Option<PgNumericText>>, _>(row, idx, ty, |arr| {
                format_array(arr, |n| n.0)
            })
        }
        Type::JSON_ARRAY | Type::JSONB_ARRAY => {
            decode_opt::<Vec<Option<serde_json::Value>>, _>(row, idx, ty, |arr| {
                format_array(arr, |v| v.to_string())
            })
        }
        _ => match ty.kind() {
            Kind::Range(_) => {
                decode_opt::<PgRangeText, _>(row, idx, ty, |r| CellValue::Text(r.0))
            }
            Kind::Array(_) => {
                decode_opt::<PgGenericArrayText, _>(row, idx, ty, |a| CellValue::Array(a.0))
            }
            _ => decode_fallback(row, idx, ty),
        },
    }
}

fn format_array<T, F: Fn(T) -> String>(items: Vec<Option<T>>, f: F) -> CellValue {
    let parts: Vec<String> = items
        .into_iter()
        .map(|opt| opt.map(&f).unwrap_or_else(|| "NULL".into()))
        .collect();
    CellValue::Array(format!("{{{}}}", parts.join(", ")))
}

/// Fallback decoder for unknown/custom types: returns UTF-8 text when valid (e.g., enums and
/// text-format custom types), or a human-readable `<type (N bytes)>` placeholder — never raw hex
/// (only `bytea` uses `CellValue::Bytes`).
fn decode_fallback(row: &Row, idx: usize, ty: &Type) -> CellValue {
    match row.try_get::<_, Option<String>>(idx) {
        Ok(Some(text)) => return CellValue::Text(text),
        Ok(None) => return CellValue::Null,
        Err(_) => {}
    }
    match row.try_get::<_, RawFallback>(idx) {
        Ok(RawFallback(None)) => CellValue::Null,
        Ok(RawFallback(Some(bytes))) => match String::from_utf8(bytes) {
            Ok(s) => CellValue::Text(s),
            Err(err) => {
                let len = err.into_bytes().len();
                CellValue::Text(format!("<{} ({len} bytes)>", ty.name()))
            }
        },
        Err(_) => CellValue::Text(format!("<{}: unreadable>", ty.name())),
    }
}

// ---------------------------------------------------------------------------
// PostgreSQL binary wire format decoders
// ---------------------------------------------------------------------------

fn decode_pg_numeric_binary(raw: &[u8]) -> Result<String, Box<dyn Error + Sync + Send>> {
    if raw.len() < 8 {
        return Err("numeric payload too short".into());
    }
    let ndigits = u16::from_be_bytes([raw[0], raw[1]]) as usize;
    let weight = i16::from_be_bytes([raw[2], raw[3]]) as i32;
    let sign = u16::from_be_bytes([raw[4], raw[5]]);
    let dscale = u16::from_be_bytes([raw[6], raw[7]]) as usize;

    match sign {
        0xC000 => return Ok("NaN".into()),
        0xD000 => return Ok("Infinity".into()),
        0xF000 => return Ok("-Infinity".into()),
        0x0000 | 0x4000 => {}
        _ => return Err(format!("unknown numeric sign 0x{sign:04x}").into()),
    }

    if raw.len() < 8 + ndigits * 2 {
        return Err("truncated numeric digits".into());
    }

    let mut digits = Vec::with_capacity(ndigits);
    for i in 0..ndigits {
        let off = 8 + i * 2;
        digits.push(u16::from_be_bytes([raw[off], raw[off + 1]]));
    }

    let mut out = String::new();
    if sign == 0x4000 {
        out.push('-');
    }

    if ndigits == 0 {
        out.push('0');
        if dscale > 0 {
            out.push('.');
            for _ in 0..dscale {
                out.push('0');
            }
        }
        return Ok(out);
    }

    // Integer part: base-10000 groups from index 0..=weight
    if weight < 0 {
        out.push('0');
    } else {
        for g in 0..=(weight as usize) {
            let d = digits.get(g).copied().unwrap_or(0);
            if g == 0 {
                out.push_str(&d.to_string());
            } else {
                out.push_str(&format!("{d:04}"));
            }
        }
    }

    // Fractional part: exactly `dscale` decimal digits
    if dscale > 0 {
        out.push('.');
        let mut frac = String::with_capacity(dscale + 4);
        if weight < -1 {
            let leading_zero_groups = (-weight - 1) as usize;
            for _ in 0..leading_zero_groups {
                frac.push_str("0000");
                if frac.len() >= dscale {
                    break;
                }
            }
        }
        let frac_start = if weight < 0 {
            0
        } else {
            (weight + 1) as usize
        };
        for &d in digits.iter().skip(frac_start) {
            if frac.len() >= dscale {
                break;
            }
            frac.push_str(&format!("{d:04}"));
        }
        while frac.len() < dscale {
            frac.push('0');
        }
        frac.truncate(dscale);
        out.push_str(&frac);
    }

    Ok(out)
}

fn decode_pg_timetz_binary(raw: &[u8]) -> Result<String, Box<dyn Error + Sync + Send>> {
    if raw.len() != 12 {
        return Err("invalid timetz payload length".into());
    }
    let usec = i64::from_be_bytes(raw[0..8].try_into()?);
    // Postgres stores zone as seconds WEST of UTC (positive = west = negative ISO offset).
    let tz_west_secs = i32::from_be_bytes(raw[8..12].try_into()?);

    let total_secs = usec.div_euclid(1_000_000);
    let micros = usec.rem_euclid(1_000_000);
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;

    let tz_east = -tz_west_secs;
    let tz_sign = if tz_east >= 0 { '+' } else { '-' };
    let tz_abs = tz_east.unsigned_abs();
    let tz_h = tz_abs / 3600;
    let tz_m = (tz_abs % 3600) / 60;
    let tz_s = tz_abs % 60;

    let mut out = format!("{hours:02}:{mins:02}:{secs:02}");
    if micros > 0 {
        let frac = format!("{micros:06}");
        out.push('.');
        out.push_str(frac.trim_end_matches('0'));
    }
    if tz_s > 0 {
        out.push_str(&format!("{tz_sign}{tz_h:02}:{tz_m:02}:{tz_s:02}"));
    } else {
        out.push_str(&format!("{tz_sign}{tz_h:02}:{tz_m:02}"));
    }
    Ok(out)
}

fn decode_pg_interval_binary(raw: &[u8]) -> Result<String, Box<dyn Error + Sync + Send>> {
    if raw.len() != 16 {
        return Err("invalid interval payload length".into());
    }
    let usec = i64::from_be_bytes(raw[0..8].try_into()?);
    let days = i32::from_be_bytes(raw[8..12].try_into()?);
    let months = i32::from_be_bytes(raw[12..16].try_into()?);

    let years = months / 12;
    let rem_months = months % 12;

    let mut parts = Vec::new();
    if years != 0 {
        parts.push(format!("{years} {}", if years.abs() == 1 { "year" } else { "years" }));
    }
    if rem_months != 0 {
        parts.push(format!(
            "{rem_months} {}",
            if rem_months.abs() == 1 { "mon" } else { "mons" }
        ));
    }
    if days != 0 {
        parts.push(format!("{days} {}", if days.abs() == 1 { "day" } else { "days" }));
    }
    if usec != 0 || parts.is_empty() {
        let neg = usec < 0;
        let abs_u = usec.unsigned_abs();
        let total_secs = abs_u / 1_000_000;
        let micros = abs_u % 1_000_000;
        let h = total_secs / 3600;
        let m = (total_secs % 3600) / 60;
        let s = total_secs % 60;
        let sign = if neg { "-" } else { "" };
        let mut t = format!("{sign}{h:02}:{m:02}:{s:02}");
        if micros > 0 {
            let frac = format!("{micros:06}");
            t.push('.');
            t.push_str(frac.trim_end_matches('0'));
        }
        parts.push(t);
    }
    Ok(parts.join(" "))
}

fn decode_pg_money_binary(raw: &[u8]) -> Result<String, Box<dyn Error + Sync + Send>> {
    if raw.len() != 8 {
        return Err("invalid money payload length".into());
    }
    let cents = i64::from_be_bytes(raw.try_into()?);
    let neg = cents < 0;
    let abs = cents.unsigned_abs();
    let whole = abs / 100;
    let frac = abs % 100;
    if neg {
        Ok(format!("-${whole}.{frac:02}"))
    } else {
        Ok(format!("${whole}.{frac:02}"))
    }
}

fn decode_pg_inet_binary(raw: &[u8]) -> Result<String, Box<dyn Error + Sync + Send>> {
    if raw.len() < 4 {
        return Err("invalid inet payload length".into());
    }
    let family = raw[0];
    let bits = raw[1];
    let is_cidr = raw[2] != 0;
    let len = raw[3] as usize;
    if raw.len() != 4 + len {
        return Err("truncated inet address".into());
    }
    let addr_bytes = &raw[4..];
    match (family, len) {
        (2, 4) => {
            let ip = Ipv4Addr::new(addr_bytes[0], addr_bytes[1], addr_bytes[2], addr_bytes[3]);
            if is_cidr || bits < 32 {
                Ok(format!("{ip}/{bits}"))
            } else {
                Ok(ip.to_string())
            }
        }
        (3, 16) => {
            let octets: [u8; 16] = addr_bytes.try_into()?;
            let ip = Ipv6Addr::from(octets);
            if is_cidr || bits < 128 {
                Ok(format!("{ip}/{bits}"))
            } else {
                Ok(ip.to_string())
            }
        }
        _ => Err(format!("unsupported inet family {family} len {len}").into()),
    }
}

fn decode_pg_range_binary(ty: &Type, raw: &[u8]) -> Result<String, Box<dyn Error + Sync + Send>> {
    if raw.is_empty() {
        return Err("empty range payload".into());
    }
    let flags = raw[0];
    const RANGE_EMPTY: u8 = 0x01;
    const RANGE_LB_INC: u8 = 0x02;
    const RANGE_UB_INC: u8 = 0x04;
    const RANGE_LB_INF: u8 = 0x08;
    const RANGE_UB_INF: u8 = 0x10;

    if flags & RANGE_EMPTY != 0 {
        return Ok("empty".into());
    }

    let elem_ty = match ty.kind() {
        Kind::Range(inner) => inner,
        _ => return Err("not a range type".into()),
    };

    let mut pos = 1usize;
    let lower = if flags & RANGE_LB_INF != 0 {
        String::new()
    } else {
        if pos + 4 > raw.len() {
            return Err("truncated range lower bound length".into());
        }
        let len = i32::from_be_bytes(raw[pos..pos + 4].try_into()?) as usize;
        pos += 4;
        if pos + len > raw.len() {
            return Err("truncated range lower bound".into());
        }
        let val = decode_binary_element(elem_ty, &raw[pos..pos + len])?;
        pos += len;
        val
    };

    let upper = if flags & RANGE_UB_INF != 0 {
        String::new()
    } else {
        if pos + 4 > raw.len() {
            return Err("truncated range upper bound length".into());
        }
        let len = i32::from_be_bytes(raw[pos..pos + 4].try_into()?) as usize;
        pos += 4;
        if pos + len > raw.len() {
            return Err("truncated range upper bound".into());
        }
        decode_binary_element(elem_ty, &raw[pos..pos + len])?
    };

    let open = if flags & RANGE_LB_INC != 0 { '[' } else { '(' };
    let close = if flags & RANGE_UB_INC != 0 { ']' } else { ')' };
    Ok(format!("{open}{lower},{upper}{close}"))
}

fn decode_pg_array_binary(ty: &Type, raw: &[u8]) -> Result<String, Box<dyn Error + Sync + Send>> {
    if raw.len() < 12 {
        return Err("array payload too short".into());
    }
    let ndim = i32::from_be_bytes(raw[0..4].try_into()?);
    let _has_null = i32::from_be_bytes(raw[4..8].try_into()?);
    let _elem_oid = u32::from_be_bytes(raw[8..12].try_into()?);

    if ndim <= 0 {
        return Ok("{}".into());
    }
    let elem_ty = match ty.kind() {
        Kind::Array(inner) => inner,
        _ => return Err("not an array type".into()),
    };

    let mut pos = 12usize;
    let mut total_elems = 1usize;
    for _ in 0..ndim {
        if pos + 8 > raw.len() {
            return Err("truncated array dimension header".into());
        }
        let dim = i32::from_be_bytes(raw[pos..pos + 4].try_into()?) as usize;
        pos += 8; // dim + lower_bound
        total_elems = total_elems.saturating_mul(dim);
    }

    let mut parts = Vec::with_capacity(total_elems);
    for _ in 0..total_elems {
        if pos + 4 > raw.len() {
            return Err("truncated array element length".into());
        }
        let len = i32::from_be_bytes(raw[pos..pos + 4].try_into()?);
        pos += 4;
        if len < 0 {
            parts.push("NULL".to_string());
        } else {
            let ulen = len as usize;
            if pos + ulen > raw.len() {
                return Err("truncated array element payload".into());
            }
            let text = decode_binary_element(elem_ty, &raw[pos..pos + ulen])?;
            pos += ulen;
            parts.push(text);
        }
    }

    Ok(format!("{{{}}}", parts.join(", ")))
}

fn decode_binary_element(ty: &Type, raw: &[u8]) -> Result<String, Box<dyn Error + Sync + Send>> {
    match *ty {
        Type::INT2 => Ok(i16::from_sql(ty, raw)?.to_string()),
        Type::INT4 => Ok(i32::from_sql(ty, raw)?.to_string()),
        Type::INT8 => Ok(i64::from_sql(ty, raw)?.to_string()),
        Type::FLOAT4 => Ok(f32::from_sql(ty, raw)?.to_string()),
        Type::FLOAT8 => Ok(f64::from_sql(ty, raw)?.to_string()),
        Type::BOOL => Ok(bool::from_sql(ty, raw)?.to_string()),
        Type::NUMERIC => decode_pg_numeric_binary(raw),
        Type::UUID => Ok(Uuid::from_sql(ty, raw)?.to_string()),
        Type::DATE => Ok(NaiveDate::from_sql(ty, raw)?.to_string()),
        Type::TIME => Ok(NaiveTime::from_sql(ty, raw)?.to_string()),
        Type::TIMETZ => decode_pg_timetz_binary(raw),
        Type::TIMESTAMP => Ok(NaiveDateTime::from_sql(ty, raw)?
            .format("%Y-%m-%d %H:%M:%S%.f")
            .to_string()),
        Type::TIMESTAMPTZ => Ok(DateTime::<Utc>::from_sql(ty, raw)?.to_rfc3339()),
        Type::INTERVAL => decode_pg_interval_binary(raw),
        Type::MONEY => decode_pg_money_binary(raw),
        Type::INET | Type::CIDR => decode_pg_inet_binary(raw),
        Type::JSON | Type::JSONB => Ok(serde_json::Value::from_sql(ty, raw)?.to_string()),
        _ => match std::str::from_utf8(raw) {
            Ok(s) => Ok(s.to_string()),
            Err(_) => Ok(format!("<{} ({} bytes)>", ty.name(), raw.len())),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_array_handles_nulls() {
        let val = format_array(vec![Some(1), None, Some(3)], |n| n.to_string());
        assert_eq!(val, CellValue::Array("{1, NULL, 3}".into()));
    }

    #[test]
    fn numeric_binary_decodes_arbitrary_precision_and_special_values() {
        // NaN
        assert_eq!(
            decode_pg_numeric_binary(&[0, 0, 0, 0, 0xC0, 0x00, 0, 0]).unwrap(),
            "NaN"
        );
        // Infinity & -Infinity
        assert_eq!(
            decode_pg_numeric_binary(&[0, 0, 0, 0, 0xD0, 0x00, 0, 0]).unwrap(),
            "Infinity"
        );
        assert_eq!(
            decode_pg_numeric_binary(&[0, 0, 0, 0, 0xF0, 0x00, 0, 0]).unwrap(),
            "-Infinity"
        );

        // 40-digit number: -123456789012345678901234567890.1234567890
        // Integer part groups (base 10000): 12, 3456, 7890, 1234, 5678, 9012, 3456, 7890 (weight = 7)
        // Fractional groups: 1234, 5678, 9000 (dscale = 10)
        let groups: [u16; 11] = [12, 3456, 7890, 1234, 5678, 9012, 3456, 7890, 1234, 5678, 9000];
        let mut payload = Vec::new();
        payload.extend_from_slice(&(groups.len() as u16).to_be_bytes());
        payload.extend_from_slice(&7i16.to_be_bytes());
        payload.extend_from_slice(&0x4000u16.to_be_bytes()); // negative
        payload.extend_from_slice(&10u16.to_be_bytes()); // dscale = 10
        for g in groups {
            payload.extend_from_slice(&g.to_be_bytes());
        }
        assert_eq!(
            decode_pg_numeric_binary(&payload).unwrap(),
            "-123456789012345678901234567890.1234567890"
        );
    }

    #[test]
    fn timetz_interval_money_inet_binary_decoders() {
        // 14:30:05.5+07:00 => usec = ((14*3600+30*60+5)*1_000_000 + 500_000), tz_west = -25200
        let usec: i64 = (14 * 3600 + 30 * 60 + 5) * 1_000_000 + 500_000;
        let tz_west: i32 = -7 * 3600;
        let mut tz_buf = Vec::new();
        tz_buf.extend_from_slice(&usec.to_be_bytes());
        tz_buf.extend_from_slice(&tz_west.to_be_bytes());
        assert_eq!(decode_pg_timetz_binary(&tz_buf).unwrap(), "14:30:05.5+07:00");

        // interval: 1 year 2 mons 3 days 04:05:06
        let mut iv_buf = Vec::new();
        let iv_usec: i64 = (4 * 3600 + 5 * 60 + 6) * 1_000_000;
        iv_buf.extend_from_slice(&iv_usec.to_be_bytes());
        iv_buf.extend_from_slice(&3i32.to_be_bytes());
        iv_buf.extend_from_slice(&14i32.to_be_bytes());
        assert_eq!(
            decode_pg_interval_binary(&iv_buf).unwrap(),
            "1 year 2 mons 3 days 04:05:06"
        );

        // money: -$123.45
        let money_buf = (-12345i64).to_be_bytes();
        assert_eq!(decode_pg_money_binary(&money_buf).unwrap(), "-$123.45");

        // inet: 192.168.1.0/24
        assert_eq!(
            decode_pg_inet_binary(&[2, 24, 1, 4, 192, 168, 1, 0]).unwrap(),
            "192.168.1.0/24"
        );
        // inet host: 10.0.0.5
        assert_eq!(
            decode_pg_inet_binary(&[2, 32, 0, 4, 10, 0, 0, 5]).unwrap(),
            "10.0.0.5"
        );
    }

    #[test]
    fn range_binary_decoder_handles_int4range_and_empty() {
        assert_eq!(decode_pg_range_binary(&Type::INT4_RANGE, &[0x01]).unwrap(), "empty");
        // [1,10)
        let mut buf = vec![0x02]; // RANGE_LB_INC
        buf.extend_from_slice(&4i32.to_be_bytes());
        buf.extend_from_slice(&1i32.to_be_bytes());
        buf.extend_from_slice(&4i32.to_be_bytes());
        buf.extend_from_slice(&10i32.to_be_bytes());
        assert_eq!(
            decode_pg_range_binary(&Type::INT4_RANGE, &buf).unwrap(),
            "[1,10)"
        );
    }
}
