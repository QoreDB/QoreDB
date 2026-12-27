// SPDX-License-Identifier: Apache-2.0

//! Decodes the PostgreSQL binary wire format into [`Value`].
//!
//! Prepared statements return every column in this format, including types sqlx
//! has no Rust counterpart for. Each one is rendered the way the server prints
//! it, so that a cell can be read, exported and typed back. A type unknown here
//! comes out as text when its bytes are text, and as `\x…` otherwise: raw bytes
//! must never reach the interface dressed up as a string.

use std::fmt::Write as _;
use std::net::{Ipv4Addr, Ipv6Addr};

use sqlx::TypeInfo;
use sqlx::postgres::{PgTypeInfo, PgTypeKind};
use uuid::Uuid;

use qore_core::types::Value;

const DAY_MICROS: i64 = 86_400_000_000;
/// Days from 1970-01-01 to 2000-01-01, the origin of PostgreSQL dates.
const PG_EPOCH_DAYS: i64 = 10_957;

#[derive(Default)]
pub(crate) struct DecodeContext {
    /// Decimals of `money`, which follow `lc_monetary` on the server and are
    /// not sent with the value.
    pub(crate) money_scale: Option<usize>,
}

pub(crate) fn decode(info: &PgTypeInfo, bytes: &[u8], ctx: &DecodeContext) -> Value {
    let oid = info.oid().map_or(0, |oid| oid.0);
    typed(oid, Some(info), bytes, ctx).unwrap_or_else(|| opaque(bytes))
}

/// `None` when the bytes do not have the layout the type announces.
fn typed(oid: u32, info: Option<&PgTypeInfo>, bytes: &[u8], ctx: &DecodeContext) -> Option<Value> {
    match info.map(PgTypeInfo::kind) {
        Some(PgTypeKind::Domain(base)) => {
            return typed(base.oid().map_or(0, |oid| oid.0), Some(base), bytes, ctx);
        }
        Some(PgTypeKind::Enum(_)) => return utf8(bytes),
        Some(PgTypeKind::Array(element)) => return array(bytes, Some(element), ctx),
        Some(PgTypeKind::Range(element)) => {
            let element_oid = element.oid().map_or(0, |oid| oid.0);
            return range(bytes, element_oid, Some(element), ctx).map(Value::Text);
        }
        Some(PgTypeKind::Composite(fields)) => {
            let infos: Vec<_> = fields.iter().map(|(_, info)| info).collect();
            return record(bytes, &infos, ctx);
        }
        _ => {}
    }

    let mut buf = Reader(bytes);
    let value = match oid {
        16 => Value::Bool(buf.u8()? != 0),
        17 => return Some(Value::Bytes(bytes.to_vec())),
        20 => Value::Int(buf.i64()?),
        21 => Value::Int(buf.i16()?.into()),
        23 => Value::Int(buf.i32()?.into()),
        // oid, xid, cid and the reg* aliases
        26 | 28 | 29 | 24 | 2202..=2206 | 3734 | 3769 | 4089 | 4096 | 4191 => {
            Value::Int(buf.u32()?.into())
        }
        5069 => Value::Text(buf.u64()?.to_string()),
        // The shortest digits that name the value, as the server prints it:
        // widening 1.1 would show 1.100000023841858.
        700 => float(buf.f32()?.to_string().parse().ok()?),
        701 => float(buf.f64()?),
        1700 => return numeric(bytes).map(Value::from_decimal_text),
        790 => money(buf.i64()?, ctx.money_scale?),
        // text and its variants, xml, refcursor, unknown, cstring
        18 | 19 | 25 | 142 | 705 | 1042 | 1043 | 1790 | 2275 => return utf8(bytes),
        114 => return serde_json::from_slice(bytes).ok().map(Value::Json),
        3802 => {
            let json = buf.versioned()?;
            return serde_json::from_slice(json).ok().map(Value::Json);
        }
        4072 => return utf8(buf.versioned()?),
        2950 => return Some(Value::Text(Uuid::from_slice(bytes).ok()?.to_string())),
        1082 => Value::Text(date(buf.i32()?)),
        1083 => Value::Text(time(buf.i64()?, Fraction::Grouped)),
        1266 => Value::Text(time_tz(buf.i64()?, buf.i32()?)),
        1114 => Value::Text(timestamp(buf.i64()?, false)),
        1184 => Value::Text(timestamp(buf.i64()?, true)),
        1186 => Value::Text(interval(buf.i64()?, buf.i32()?, buf.i32()?)),
        869 | 650 => return network(bytes).map(Value::Text),
        829 | 774 => return Some(Value::Text(mac_address(bytes))),
        1560 | 1562 => return bit_string(bytes).map(Value::Text),
        600..=604 | 628 | 718 => return geometry(oid, bytes).map(Value::Text),
        3220 => {
            let lsn = buf.u64()?;
            Value::Text(format!("{:X}/{:X}", lsn >> 32, lsn & 0xFFFF_FFFF))
        }
        27 => Value::Text(format!("({},{})", buf.u32()?, buf.u16()?)),
        3614 => return text_search_vector(bytes).map(Value::Text),
        3615 => return text_search_query(bytes).map(Value::Text),
        2249 => return record(bytes, &[], ctx),
        _ => {
            if let Some(element) = range_element(oid) {
                return range(bytes, element, None, ctx).map(Value::Text);
            }
            if is_builtin_array(oid) {
                return array(bytes, None, ctx);
            }
            return extension(info?.name(), bytes).map(Value::Text);
        }
    };
    buf.0.is_empty().then_some(value)
}

/// Types of common extensions have no fixed OID, only a name.
fn extension(name: &str, bytes: &[u8]) -> Option<String> {
    let mut buf = Reader(bytes);
    let name = name.rsplit('.').next().unwrap_or(name).trim_matches('"');
    if name.eq_ignore_ascii_case("ltree")
        || name.eq_ignore_ascii_case("lquery")
        || name.eq_ignore_ascii_case("ltxtquery")
    {
        return String::from_utf8(buf.versioned()?.to_vec()).ok();
    }
    if name.eq_ignore_ascii_case("hstore") {
        let mut pairs = Vec::new();
        for _ in 0..buf.i32()? {
            let key = quoted(buf.sized()??);
            let value = buf.sized()?.map_or_else(|| "NULL".to_string(), quoted);
            pairs.push(format!("{key}=>{value}"));
        }
        return Some(pairs.join(", "));
    }
    if name.eq_ignore_ascii_case("vector") {
        let (dimensions, _unused) = (buf.u16()?, buf.u16()?);
        let mut parts = Vec::with_capacity(dimensions.into());
        for _ in 0..dimensions {
            parts.push(buf.f32()?.to_string());
        }
        return Some(format!("[{}]", parts.join(",")));
    }
    None
}

fn quoted(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn utf8(bytes: &[u8]) -> Option<Value> {
    // `"char"` sends its zero value as a NUL byte and prints it as nothing.
    if bytes == [0] {
        return Some(Value::Text(String::new()));
    }
    std::str::from_utf8(bytes)
        .ok()
        .map(|text| Value::Text(text.to_string()))
}

fn opaque(bytes: &[u8]) -> Value {
    match std::str::from_utf8(bytes) {
        Ok(text)
            if !text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) =>
        {
            Value::Text(text.to_string())
        }
        _ => Value::Text(hex(bytes)),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("\\x");
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn float(value: f64) -> Value {
    if value.is_finite() {
        Value::Float(value)
    } else {
        Value::Text(float_text(value))
    }
}

fn float_text(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..15).contains(&exponent) {
        return value.to_string();
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}e{sign}{:02}", exponent.abs())
}

/// Base 10000 digits, printed with the scale the server declares.
fn numeric(bytes: &[u8]) -> Option<String> {
    let mut buf = Reader(bytes);
    let digit_count = usize::from(buf.u16()?);
    let weight = i32::from(buf.i16()?);
    let sign = buf.u16()?;
    let scale = usize::from(buf.u16()?);
    match sign {
        0xC000 => return Some("NaN".into()),
        0xD000 => return Some("Infinity".into()),
        0xF000 => return Some("-Infinity".into()),
        _ => {}
    }
    let mut digits = Vec::with_capacity(digit_count);
    for _ in 0..digit_count {
        digits.push(buf.u16()?);
    }
    let digit = |position: i32| {
        usize::try_from(position)
            .ok()
            .and_then(|position| digits.get(position))
            .copied()
            .unwrap_or(0)
    };

    let mut text = String::new();
    if sign == 0x4000 {
        text.push('-');
    }
    let _ = write!(text, "{}", if weight < 0 { 0 } else { digit(0) });
    for position in 1..=weight {
        let _ = write!(text, "{:04}", digit(position));
    }
    if scale > 0 {
        text.push('.');
        let end = text.len() + scale;
        let mut position = weight + 1;
        while text.len() < end {
            let _ = write!(text, "{:04}", digit(position));
            position += 1;
        }
        text.truncate(end);
    }
    Some(text)
}

fn money(amount: i64, scale: usize) -> Value {
    let digits = format!("{:0width$}", amount.unsigned_abs(), width = scale + 1);
    let (units, cents) = digits.split_at(digits.len() - scale);
    let sign = if amount < 0 { "-" } else { "" };
    let point = if scale > 0 { "." } else { "" };
    Value::from_decimal_text(format!("{sign}{units}{point}{cents}"))
}

/// Proleptic Gregorian calendar, over the whole range of the server: chrono
/// panics on the values PostgreSQL uses for `infinity`.
fn calendar(days_since_2000: i64) -> (String, bool) {
    let days = days_since_2000 + PG_EPOCH_DAYS + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let before_christ = year <= 0;
    let year = if before_christ { 1 - year } else { year };
    (format!("{year:04}-{month:02}-{day:02}"), before_christ)
}

fn date(days: i32) -> String {
    match days {
        i32::MAX => "infinity".into(),
        i32::MIN => "-infinity".into(),
        _ => match calendar(days.into()) {
            (date, true) => format!("{date} BC"),
            (date, false) => date,
        },
    }
}

fn timestamp(micros: i64, utc: bool) -> String {
    match micros {
        i64::MAX => return "infinity".into(),
        i64::MIN => return "-infinity".into(),
        _ => {}
    }
    let (date, before_christ) = calendar(micros.div_euclid(DAY_MICROS));
    let time = time(micros.rem_euclid(DAY_MICROS), Fraction::Grouped);
    match (utc, before_christ) {
        (false, false) => format!("{date} {time}"),
        (false, true) => format!("{date} {time} BC"),
        (true, false) => format!("{date}T{time}+00:00"),
        // RFC 3339 has no such years; this is what the server accepts back.
        (true, true) => format!("{date} {time}+00 BC"),
    }
}

#[derive(Clone, Copy)]
enum Fraction {
    /// 3 or 6 digits, as the other drivers print times.
    Grouped,
    /// As few digits as needed, as PostgreSQL prints them.
    Trimmed,
}

fn time(micros: i64, fraction: Fraction) -> String {
    let seconds = micros / 1_000_000;
    let mut text = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    let micros = micros % 1_000_000;
    if micros != 0 {
        let digits = format!("{micros:06}");
        let digits = match fraction {
            Fraction::Grouped if micros % 1000 == 0 => &digits[..3],
            Fraction::Grouped => &digits,
            Fraction::Trimmed => digits.trim_end_matches('0'),
        };
        let _ = write!(text, ".{digits}");
    }
    text
}

fn time_tz(micros: i64, seconds_west: i32) -> String {
    let mut text = time(micros, Fraction::Trimmed);
    let offset = seconds_west.unsigned_abs();
    text.push(if seconds_west > 0 { '-' } else { '+' });
    let _ = write!(text, "{:02}", offset / 3600);
    if !offset.is_multiple_of(3600) {
        let _ = write!(text, ":{:02}", offset / 60 % 60);
    }
    if !offset.is_multiple_of(60) {
        let _ = write!(text, ":{:02}", offset % 60);
    }
    text
}

fn interval(micros: i64, days: i32, months: i32) -> String {
    match (micros, days, months) {
        (i64::MAX, i32::MAX, i32::MAX) => return "infinity".into(),
        (i64::MIN, i32::MIN, i32::MIN) => return "-infinity".into(),
        _ => {}
    }
    let mut parts = Vec::new();
    let mut after_negative = false;
    for (amount, unit) in [(months / 12, "year"), (months % 12, "mon"), (days, "day")] {
        if amount != 0 {
            let sign = if after_negative && amount > 0 {
                "+"
            } else {
                ""
            };
            let plural = if amount == 1 { "" } else { "s" };
            parts.push(format!("{sign}{amount} {unit}{plural}"));
            after_negative = amount < 0;
        }
    }
    if micros != 0 || parts.is_empty() {
        let sign = match (micros < 0, after_negative) {
            (true, _) => "-",
            (false, true) => "+",
            _ => "",
        };
        // `i64::MIN` micros has no positive counterpart; it is not a valid time.
        parts.push(format!(
            "{sign}{}",
            time(micros.saturating_abs(), Fraction::Trimmed)
        ));
    }
    parts.join(" ")
}

fn network(bytes: &[u8]) -> Option<String> {
    let mut buf = Reader(bytes);
    let (_family, bits, is_cidr, length) = (buf.u8()?, buf.u8()?, buf.u8()?, buf.u8()?);
    let (address, full) = match length {
        4 => {
            let octets: [u8; 4] = buf.0.try_into().ok()?;
            (Ipv4Addr::from(octets).to_string(), 32)
        }
        16 => {
            let octets: [u8; 16] = buf.0.try_into().ok()?;
            (Ipv6Addr::from(octets).to_string(), 128)
        }
        _ => return None,
    };
    Some(if is_cidr != 0 || bits != full {
        format!("{address}/{bits}")
    } else {
        address
    })
}

fn mac_address(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn bit_string(bytes: &[u8]) -> Option<String> {
    let mut buf = Reader(bytes);
    let length = usize::try_from(buf.i32()?).ok()?;
    if buf.0.len() != length.div_ceil(8) {
        return None;
    }
    Some(
        (0..length)
            .map(|bit| {
                if buf.0[bit / 8] & (0x80 >> (bit % 8)) != 0 {
                    '1'
                } else {
                    '0'
                }
            })
            .collect(),
    )
}

fn geometry(oid: u32, bytes: &[u8]) -> Option<String> {
    let mut buf = Reader(bytes);
    let text = match oid {
        600 => buf.point()?,
        601 => format!("[{},{}]", buf.point()?, buf.point()?),
        603 => format!("{},{}", buf.point()?, buf.point()?),
        602 => {
            let closed = buf.u8()? != 0;
            let points = buf.points()?;
            if closed {
                format!("({points})")
            } else {
                format!("[{points}]")
            }
        }
        604 => format!("({})", buf.points()?),
        628 => {
            let (a, b, c) = (buf.f64()?, buf.f64()?, buf.f64()?);
            format!("{{{},{},{}}}", float_text(a), float_text(b), float_text(c))
        }
        718 => {
            let centre = buf.point()?;
            format!("<{centre},{}>", float_text(buf.f64()?))
        }
        _ => return None,
    };
    buf.0.is_empty().then_some(text)
}

fn lexeme(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    Some(format!(
        "'{}'",
        text.replace('\\', "\\\\").replace('\'', "''")
    ))
}

fn text_search_vector(bytes: &[u8]) -> Option<String> {
    let mut buf = Reader(bytes);
    let mut words = Vec::new();
    for _ in 0..buf.i32()? {
        let mut word = lexeme(buf.c_string()?)?;
        let count = buf.u16()?;
        for index in 0..count {
            let position = buf.u16()?;
            word.push(if index == 0 { ':' } else { ',' });
            let _ = write!(word, "{}", position & 0x3FFF);
            word.push_str(["", "C", "B", "A"][usize::from(position >> 14)]);
        }
        words.push(word);
    }
    Some(words.join(" "))
}

/// Operators come before their operands, the right one first.
fn text_search_query(bytes: &[u8]) -> Option<String> {
    const NOT: u8 = 1;
    const AND: u8 = 2;
    const OR: u8 = 3;
    const PHRASE: u8 = 4;
    const MAX_DEPTH: usize = 256;

    fn priority(operator: u8) -> u8 {
        match operator {
            OR => 1,
            AND => 2,
            PHRASE => 3,
            _ => 4,
        }
    }

    fn node(buf: &mut Reader<'_>, parent: u8, right: bool, depth: usize) -> Option<String> {
        if depth > MAX_DEPTH {
            return None;
        }
        if buf.u8()? == 1 {
            let (weights, prefix) = (buf.u8()?, buf.u8()? != 0);
            let mut word = lexeme(buf.c_string()?)?;
            if weights != 0 || prefix {
                word.push(':');
            }
            if prefix {
                word.push('*');
            }
            for (bit, letter) in [(8, 'A'), (4, 'B'), (2, 'C'), (1, 'D')] {
                if weights & bit != 0 {
                    word.push(letter);
                }
            }
            return Some(word);
        }
        let operator = buf.u8()?;
        let level = priority(operator);
        if operator == NOT {
            let operand = node(buf, level, false, depth + 1)?;
            let text = format!("!{operand}");
            return Some(if level < parent {
                format!("( {text} )")
            } else {
                text
            });
        }
        let symbol = match operator {
            AND => "&".to_string(),
            OR => "|".to_string(),
            PHRASE => match buf.u16()? {
                1 => "<->".to_string(),
                distance => format!("<{distance}>"),
            },
            _ => return None,
        };
        let after = node(buf, level, true, depth + 1)?;
        let before = node(buf, level, false, depth + 1)?;
        let text = format!("{before} {symbol} {after}");
        // Phrase operators are not associative.
        let parentheses = level < parent || (operator == PHRASE && level == parent && right);
        Some(if parentheses {
            format!("( {text} )")
        } else {
            text
        })
    }

    let mut buf = Reader(bytes);
    if buf.i32()? == 0 {
        return Some(String::new());
    }
    node(&mut buf, 0, false, 0)
}

fn range_element(oid: u32) -> Option<u32> {
    Some(match oid {
        3904 => 23,
        3906 => 1700,
        3908 => 1114,
        3910 => 1184,
        3912 => 1082,
        3926 => 20,
        _ => return None,
    })
}

fn range(
    bytes: &[u8],
    element_oid: u32,
    element: Option<&PgTypeInfo>,
    ctx: &DecodeContext,
) -> Option<String> {
    const EMPTY: u8 = 0x01;
    const LOWER_INCLUSIVE: u8 = 0x02;
    const UPPER_INCLUSIVE: u8 = 0x04;
    const LOWER_INFINITE: u8 = 0x08;
    const UPPER_INFINITE: u8 = 0x10;

    let mut buf = Reader(bytes);
    let flags = buf.u8()?;
    if flags & EMPTY != 0 {
        return Some("empty".into());
    }
    let mut bound = |infinite: u8| {
        if flags & infinite != 0 {
            return Some(String::new());
        }
        let value = nested(element_oid, element, buf.sized()??, ctx);
        Some(quote_member(&value))
    };
    let (lower, upper) = (bound(LOWER_INFINITE)?, bound(UPPER_INFINITE)?);
    let open = if flags & LOWER_INCLUSIVE != 0 {
        '['
    } else {
        '('
    };
    let close = if flags & UPPER_INCLUSIVE != 0 {
        ']'
    } else {
        ')'
    };
    Some(format!("{open}{lower},{upper}{close}"))
}

fn record(bytes: &[u8], fields: &[&PgTypeInfo], ctx: &DecodeContext) -> Option<Value> {
    let mut buf = Reader(bytes);
    let mut members = Vec::new();
    for index in 0..usize::try_from(buf.i32()?).ok()? {
        let oid = buf.u32()?;
        // The declaration may lag behind an `ALTER TYPE`; the wire decides.
        let info = fields
            .get(index)
            .copied()
            .filter(|info| info.oid().is_some_and(|known| known.0 == oid));
        members.push(match buf.sized()? {
            Some(bytes) => quote_member(&nested(oid, info, bytes, ctx)),
            None => String::new(),
        });
    }
    Some(Value::Text(format!("({})", members.join(","))))
}

/// A value as it is written inside a range, a record or an array literal.
fn nested(oid: u32, info: Option<&PgTypeInfo>, bytes: &[u8], ctx: &DecodeContext) -> String {
    // Going through a number would drop the trailing zeros of the scale.
    if oid == 1700
        && let Some(text) = numeric(bytes)
    {
        return text;
    }
    member_text(&typed(oid, info, bytes, ctx).unwrap_or_else(|| opaque(bytes)))
}

pub(crate) fn member_text(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(true) => "t".into(),
        Value::Bool(false) => "f".into(),
        Value::Int(value) => value.to_string(),
        Value::Float(value) => float_text(*value),
        Value::Text(text) => text.clone(),
        Value::Bytes(bytes) => hex(bytes),
        Value::Json(json) => json.to_string(),
        Value::Array(values) => {
            let members: Vec<_> = values
                .iter()
                .map(|value| {
                    let text = member_text(value);
                    let is_literal = matches!(value, Value::Null | Value::Array(_));
                    if !is_literal && needs_quotes_in_array(&text) {
                        quoted(text.as_bytes())
                    } else {
                        text
                    }
                })
                .collect();
            format!("{{{}}}", members.join(","))
        }
    }
}

fn needs_quotes_in_array(text: &str) -> bool {
    text.is_empty()
        || text.eq_ignore_ascii_case("null")
        || text.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '\\' | '{' | '}' | ','))
}

fn quote_member(text: &str) -> String {
    let needs_quotes = text.is_empty()
        || text.contains(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\\' | '(' | ')' | '[' | ']' | ',')
        });
    if needs_quotes {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn is_builtin_array(oid: u32) -> bool {
    matches!(
        oid,
        22 | 30 | 143 | 199 | 629 | 651 | 719 | 775 | 791 | 1000
            ..=1022
                | 1027
                | 1028
                | 1040
                | 1041
                | 1115
                | 1182
                | 1183
                | 1185
                | 1187
                | 1231
                | 1270
                | 1561
                | 1563
                | 2287
                | 2949
                | 2951
                | 3221
                | 3643
                | 3645
                | 3807
                | 3905
                | 3907
                | 3909
                | 3911
                | 3913
                | 3927
                | 4073
    )
}

fn array(bytes: &[u8], element: Option<&PgTypeInfo>, ctx: &DecodeContext) -> Option<Value> {
    /// The server refuses more than 6 dimensions.
    const MAX_DIMENSIONS: usize = 6;

    fn build(items: &mut std::vec::IntoIter<Value>, dimensions: &[usize]) -> Value {
        match dimensions {
            [] => Value::Array(Vec::new()),
            [length] => Value::Array(items.take(*length).collect()),
            [length, rest @ ..] => Value::Array((0..*length).map(|_| build(items, rest)).collect()),
        }
    }

    let mut buf = Reader(bytes);
    let dimension_count = usize::try_from(buf.i32()?).ok()?;
    let _has_nulls = buf.i32()?;
    let element_oid = buf.u32()?;
    if dimension_count > MAX_DIMENSIONS {
        return None;
    }
    let mut dimensions = Vec::with_capacity(dimension_count);
    for _ in 0..dimension_count {
        dimensions.push(usize::try_from(buf.i32()?).ok()?);
        let _lower_bound = buf.i32()?;
    }
    let mut items = Vec::new();
    while !buf.0.is_empty() {
        items.push(match buf.sized()? {
            Some(bytes) => typed(element_oid, element, bytes, ctx).unwrap_or_else(|| opaque(bytes)),
            None => Value::Null,
        });
    }
    let expected = dimensions
        .iter()
        .try_fold(1usize, |total, length| total.checked_mul(*length))?;
    if !dimensions.is_empty() && expected != items.len() {
        return None;
    }
    Some(build(&mut items.into_iter(), &dimensions))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(length)?;
        self.0 = tail;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|[byte]| byte)
    }

    fn i16(&mut self) -> Option<i16> {
        self.array().map(i16::from_be_bytes)
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_be_bytes)
    }

    fn i32(&mut self) -> Option<i32> {
        self.array().map(i32::from_be_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_be_bytes)
    }

    fn i64(&mut self) -> Option<i64> {
        self.array().map(i64::from_be_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_be_bytes)
    }

    fn f32(&mut self) -> Option<f32> {
        self.array().map(f32::from_be_bytes)
    }

    fn f64(&mut self) -> Option<f64> {
        self.array().map(f64::from_be_bytes)
    }

    /// Length-prefixed bytes; the inner `None` is SQL `NULL`.
    #[allow(clippy::option_option)]
    fn sized(&mut self) -> Option<Option<&'a [u8]>> {
        match self.i32()? {
            -1 => Some(None),
            length => self.take(usize::try_from(length).ok()?).map(Some),
        }
    }

    fn c_string(&mut self) -> Option<&'a [u8]> {
        let end = self.0.iter().position(|byte| *byte == 0)?;
        let text = self.take(end)?;
        self.take(1)?;
        Some(text)
    }

    /// The payload behind the version byte of `jsonb`, `jsonpath` and `ltree`.
    fn versioned(&mut self) -> Option<&'a [u8]> {
        (self.u8()? == 1).then(|| std::mem::take(&mut self.0))
    }

    fn point(&mut self) -> Option<String> {
        let (x, y) = (self.f64()?, self.f64()?);
        Some(format!("({},{})", float_text(x), float_text(y)))
    }

    fn points(&mut self) -> Option<String> {
        let mut points = Vec::new();
        for _ in 0..self.i32()? {
            points.push(self.point()?);
        }
        Some(points.join(","))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(oid: u32, bytes: &[u8]) -> Value {
        typed(oid, None, bytes, &DecodeContext::default()).unwrap_or_else(|| opaque(bytes))
    }

    fn text(oid: u32, bytes: &[u8]) -> String {
        match known(oid, bytes) {
            Value::Text(text) => text,
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn infinite_dates_do_not_reach_the_calendar() {
        assert_eq!(text(1082, &i32::MAX.to_be_bytes()), "infinity");
        assert_eq!(text(1082, &i32::MIN.to_be_bytes()), "-infinity");
        assert_eq!(text(1114, &i64::MAX.to_be_bytes()), "infinity");
        assert_eq!(text(1184, &i64::MIN.to_be_bytes()), "-infinity");
    }

    #[test]
    fn dates_cover_the_whole_server_range() {
        assert_eq!(text(1082, &0i32.to_be_bytes()), "2000-01-01");
        assert_eq!(text(1082, &(-1i32).to_be_bytes()), "1999-12-31");
        assert_eq!(text(1082, &59i32.to_be_bytes()), "2000-02-29");
        assert_eq!(text(1082, &(-730_119i32).to_be_bytes()), "0001-01-01");
        assert_eq!(text(1082, &(-730_120i32).to_be_bytes()), "0001-12-31 BC");
        assert_eq!(
            text(1114, &(-1i64).to_be_bytes()),
            "1999-12-31 23:59:59.999999"
        );
    }

    #[test]
    fn a_truncated_or_unknown_value_is_shown_in_hexadecimal() {
        assert_eq!(text(23, &[0, 1]), "\\x0001");
        assert_eq!(text(999_999, &[0, 1, 255]), "\\x0001ff");
        assert_eq!(text(999_999, b"plain"), "plain");
        // An array that announces more elements than it holds.
        let lying = [
            &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 23][..],
            &[127, 255, 255, 255, 0, 0, 0, 1],
        ];
        assert!(text(1007, &lying.concat()).starts_with("\\x"));
    }

    #[test]
    fn money_is_not_shown_without_the_scale_of_the_server() {
        let amount = 1234i64.to_be_bytes();
        assert_eq!(text(790, &amount), "\\x00000000000004d2");
        let scaled = |scale| {
            typed(
                790,
                None,
                &amount,
                &DecodeContext {
                    money_scale: Some(scale),
                },
            )
        };
        assert!(matches!(scaled(2), Some(Value::Float(value)) if value == 12.34));
        assert!(matches!(scaled(0), Some(Value::Float(value)) if value == 1234.0));
        assert!(matches!(money(-5, 2), Value::Float(value) if value == -0.05));
    }
}
