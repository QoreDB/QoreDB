// SPDX-License-Identifier: Apache-2.0

//! Replaces a sensitive value by another one of the same type, for the copy of
//! a database that people and agents work on.
//!
//! The substitute only depends on the key, on the group of the column and on
//! the value: equal values stay equal, so a masked column can still be joined.
//! Numbers and dates go through a permutation, so distinct values stay
//! distinct. Texts carry [`MASK_MARK`], which tells a substitute from a value
//! that was typed in the copy, wherever it has been written since.
//!
//! This hides values, it does not make a dataset anonymous: equality, `NULL`,
//! the sign and the number of digits of a number are kept.

use chrono::{Datelike, Duration, NaiveDate};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::branch::{Cell, MaskKind};

type HmacSha256 = Hmac<Sha256>;

pub const MASK_MARK: &str = "masked-";
/// The first bytes of [`MASK_MARK`], for the UUIDs.
const UUID_MARK: &str = "6d61736b";
const TOKEN_LEN: usize = 20;
const SHORT_TOKEN_LEN: usize = 6;
const KEY_LEN: usize = 32;
const ROUNDS: u8 = 8;
const CENTURY_DAYS: i64 = 36_525;
const DAY_SECONDS: u128 = 86_400;
/// Beyond that, a text is one value and not a few words.
const MAX_WORDS: usize = 3;

/// Secret of one copy. Without it, a short value cannot be found back by
/// trying them all.
#[derive(Clone)]
pub struct Substitution {
    key: [u8; KEY_LEN],
}

impl std::fmt::Debug for Substitution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Substitution(..)")
    }
}

impl Substitution {
    pub fn new(key: [u8; KEY_LEN]) -> Self {
        Self { key }
    }

    pub fn from_hex(text: &str) -> Option<Self> {
        let bytes = decode_hex(text)?;
        Some(Self::new(bytes.try_into().ok()?))
    }

    pub fn to_hex(&self) -> String {
        encode_hex(&self.key)
    }

    /// Columns that reference one another share a group, hence their
    /// substitutes. `limit` is the largest integer that all of them can hold.
    pub fn group(&self, name: &str, limit: Option<u64>) -> GroupMask {
        GroupMask {
            key: digest(&self.key, &[b"group", name.as_bytes()]),
            limit: limit.map_or(i128::MAX as u128, u128::from),
        }
    }
}

pub struct GroupMask {
    key: [u8; KEY_LEN],
    limit: u128,
}

impl GroupMask {
    /// `NULL` and the empty text stay as they are.
    pub fn apply(&self, kind: MaskKind, cell: &Cell) -> Cell {
        match (cell, kind) {
            (Cell::Null, _) => Cell::Null,
            (Cell::Text(text), _) if text.is_empty() => cell.clone(),
            (Cell::Number(text), MaskKind::Dynamic) => {
                if text
                    .trim_start_matches('-')
                    .bytes()
                    .all(|b| b.is_ascii_digit())
                {
                    Cell::Number(self.integer(text))
                } else {
                    Cell::Number(self.float(text))
                }
            }
            (Cell::Number(text), MaskKind::Decimal) => Cell::Number(self.decimal(text)),
            (Cell::Number(text), MaskKind::Float) => Cell::Number(self.float(text)),
            (Cell::Number(text), _) => Cell::Number(self.integer(text)),
            (Cell::Blob(hex), _) => Cell::Blob(encode_hex(self.token(hex.as_bytes()).as_bytes())),
            (Cell::RawText(hex), _) => Cell::Text(self.token(hex.as_bytes())),
            (Cell::Text(text), MaskKind::Date | MaskKind::Timestamp) => {
                Cell::Text(match text.as_str() {
                    "infinity" | "-infinity" => text.clone(),
                    _ => self.moment(text).unwrap_or_else(|| "2000-01-01".into()),
                })
            }
            (Cell::Text(text), MaskKind::Uuid) => Cell::Text(self.uuid(text)),
            (Cell::Text(text), MaskKind::Json) => Cell::Text(self.json(text)),
            (Cell::Text(text), _) => Cell::Text(self.text(text)),
        }
    }

    fn token(&self, value: &[u8]) -> String {
        let hash = encode_hex(&digest(&self.key, &[b"text", value]));
        format!("{MASK_MARK}{}", &hash[..TOKEN_LEN])
    }

    fn text(&self, text: &str) -> String {
        if let Some(moment) = self.moment(text) {
            return moment;
        }
        if is_uuid(text) {
            return self.uuid(text);
        }
        let trimmed = text.trim();
        if trimmed.starts_with(['{', '['])
            && serde_json::from_str::<serde::de::IgnoredAny>(trimmed).is_ok()
        {
            return self.json(text);
        }
        if is_email(trimmed) {
            return format!("{}@masked.invalid", self.token(text.as_bytes()));
        }
        // A full name keeps its two words: splitting it still works.
        let words: Vec<&str> = text.split(' ').collect();
        if (2..=MAX_WORDS).contains(&words.len()) && words.iter().all(|word| !word.is_empty()) {
            return words
                .iter()
                .map(|word| self.token(word.as_bytes()))
                .collect::<Vec<_>>()
                .join(" ");
        }
        self.token(text.as_bytes())
    }

    fn json(&self, text: &str) -> String {
        format!("{{\"masked\":\"{}\"}}", self.token(text.as_bytes()))
    }

    fn uuid(&self, text: &str) -> String {
        let canonical = text.to_ascii_lowercase();
        let hash = encode_hex(&digest(&self.key, &[b"uuid", canonical.as_bytes()]));
        format!(
            "{UUID_MARK}-{}-8{}-8{}-{}",
            &hash[..4],
            &hash[4..7],
            &hash[7..10],
            &hash[10..22]
        )
    }

    fn integer(&self, text: &str) -> String {
        let (sign, digits) = split_sign(text);
        let Ok(magnitude) = digits.parse::<u128>() else {
            return "0".to_string();
        };
        format!(
            "{sign}{}",
            self.magnitude(magnitude, digit_range(magnitude, sign))
        )
    }

    /// The same number of digits, and never past the limit: the value fits in
    /// every column of the group.
    fn magnitude(&self, value: u128, (low, high): (u128, u128)) -> u128 {
        let (low, high) = if value <= self.limit {
            (low, high.min(self.limit))
        } else {
            (low.max(self.limit + 1), high)
        };
        low + self.permute(b"integer", value - low, high - low + 1)
    }

    fn decimal(&self, text: &str) -> String {
        let (sign, digits) = split_sign(text);
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let Ok(unscaled) = format!("{whole}{fraction}").parse::<u128>() else {
            return "0".to_string();
        };
        let (low, high) = digit_range(unscaled, sign);
        let masked = low + self.permute(b"decimal", unscaled - low, high - low + 1);
        if fraction.is_empty() {
            return format!("{sign}{masked}");
        }
        let padded = format!("{masked:0>width$}", width = fraction.len() + 1);
        let (whole, fraction) = padded.split_at(padded.len() - fraction.len());
        format!("{sign}{whole}.{fraction}")
    }

    fn float(&self, text: &str) -> String {
        const EXACT: f64 = 9_007_199_254_740_992.0;
        let Ok(value) = text.parse::<f64>() else {
            return "0.0".to_string();
        };
        let (scale, digits) = if value.fract() == 0.0 {
            (1.0, value.abs())
        } else {
            (100.0, (value.abs() * 100.0).round())
        };
        if !digits.is_finite() || digits >= EXACT {
            return "0.0".to_string();
        }
        let sign = if value.is_sign_negative() { "-" } else { "" };
        let (low, high) = digit_range(digits as u128, sign);
        let masked = low + self.permute(b"float", digits as u128 - low, high - low + 1);
        format!("{:?}", (masked as f64 / scale).copysign(value))
    }

    /// `2026-12-28`, alone or followed by a time. The shape is kept.
    fn moment(&self, text: &str) -> Option<String> {
        let date = NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()?;
        if !(1..=9999).contains(&date.year()) {
            return None;
        }
        let rest = &text[10..];
        let masked = self.date(date)?;
        if rest.is_empty() {
            return Some(masked.format("%Y-%m-%d").to_string());
        }
        let time = rest.get(1..).filter(|_| rest.starts_with(['T', ' ']))?;
        let part = |range: std::ops::Range<usize>, max: u128| {
            let value = time.get(range)?.parse::<u128>().ok()?;
            (value < max).then_some(value)
        };
        let (hours, minutes) = (part(0..2, 24)?, part(3..5, 60)?);
        if time.as_bytes().get(2) != Some(&b':') {
            return None;
        }
        let has_seconds = time.as_bytes().get(5) == Some(&b':');
        let (seconds, tail) = if has_seconds {
            (part(6..8, 60)?, time.get(8..)?)
        } else {
            (0, time.get(5..)?)
        };
        // Whatever follows is a fraction or a time zone, or this is a sentence.
        if !tail
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-' | b':' | b'Z'))
        {
            return None;
        }
        let clock = if has_seconds {
            let of_day = hours * 3600 + minutes * 60 + seconds;
            let of_day = self.permute(b"seconds", of_day, DAY_SECONDS);
            format!(
                "{:02}:{:02}:{:02}",
                of_day / 3600,
                of_day / 60 % 60,
                of_day % 60
            )
        } else {
            let of_day = self.permute(b"minutes", hours * 60 + minutes, DAY_SECONDS / 60);
            format!("{:02}:{:02}", of_day / 60, of_day % 60)
        };
        Some(format!(
            "{}{}{clock}{tail}",
            masked.format("%Y-%m-%d"),
            &rest[..1]
        ))
    }

    /// Stays within the same hundred years, counted from 1900.
    fn date(&self, date: NaiveDate) -> Option<NaiveDate> {
        let origin = NaiveDate::from_ymd_opt(1900, 1, 1)?;
        let days = (date - origin).num_days();
        let block = days.div_euclid(CENTURY_DAYS) * CENTURY_DAYS;
        let (mut first, mut end) = (block, block + CENTURY_DAYS);
        // Four digits for a year, and what fits in nanoseconds still does.
        for year in [1, 1678, 2262, 10_000] {
            let limit = (NaiveDate::from_ymd_opt(year, 1, 1)? - origin).num_days();
            if limit <= days {
                first = first.max(limit);
            } else {
                end = end.min(limit);
            }
        }
        let size = (end - first) as u128;
        let masked = self.permute(b"date", (days - first) as u128, size) as i64;
        origin.checked_add_signed(Duration::days(first + masked))
    }

    /// Keyed permutation of `0..size`: a Feistel network on the next even
    /// number of bits, applied again until the result falls in the range.
    fn permute(&self, purpose: &[u8], value: u128, size: u128) -> u128 {
        if size <= 1 {
            return value;
        }
        let bits = (128 - (size - 1).leading_zeros()).max(2);
        let half = bits.div_ceil(2);
        let mask = (1u128 << half) - 1;
        let mut current = value;
        loop {
            let (mut left, mut right) = (current >> half, current & mask);
            for round in 0..ROUNDS {
                let hash = digest(
                    &self.key,
                    &[purpose, &size.to_be_bytes(), &[round], &right.to_be_bytes()],
                );
                let noise = u128::from_be_bytes(hash[..16].try_into().expect("sixteen bytes"));
                (left, right) = (right, left ^ (noise & mask));
            }
            current = (left << half) | right;
            if current < size {
                return current;
            }
        }
    }
}

/// Whether the cell holds a substitute, alone or within a longer text. Numbers
/// and dates carry no mark: they are compared with the masked column instead.
pub fn carries_mask(cell: &Cell) -> bool {
    match cell {
        Cell::Null | Cell::Number(_) => false,
        Cell::Text(text) => text_carries_mask(text),
        Cell::Blob(hex) | Cell::RawText(hex) => {
            decode_hex(hex).is_some_and(|bytes| text_carries_mask(&String::from_utf8_lossy(&bytes)))
        }
    }
}

fn text_carries_mask(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let hex_after = |mark: &str, len: usize| {
        lower.match_indices(mark).any(|(at, _)| {
            lower
                .get(at + mark.len()..at + mark.len() + len)
                .is_some_and(|tail| tail.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    };
    // A shortened token is still one; `masked-facade` is not.
    let is_shortened = lower.match_indices(MASK_MARK).any(|(at, _)| {
        let tail = &lower[at + MASK_MARK.len()..];
        let hex = tail.bytes().take_while(u8::is_ascii_hexdigit).count();
        hex >= SHORT_TOKEN_LEN && tail.as_bytes()[..hex].iter().any(u8::is_ascii_digit)
    });
    is_shortened || hex_after(MASK_MARK, TOKEN_LEN) || hex_after(&format!("{UUID_MARK}-"), 4)
}

/// Smallest and largest integers with as many digits as `value`. A negative
/// value never becomes a zero, which has no sign.
fn digit_range(value: u128, sign: &str) -> (u128, u128) {
    if value < 10 {
        return (u128::from(value > 0 && !sign.is_empty()), 9);
    }
    let low = 10u128.pow(value.ilog10());
    (low, low.checked_mul(10).map_or(u128::MAX, |next| next - 1))
}

fn split_sign(text: &str) -> (&str, &str) {
    match text.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", text),
    }
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn is_email(text: &str) -> bool {
    text.split_once('@').is_some_and(|(user, domain)| {
        !user.is_empty()
            && domain.contains('.')
            && !domain.contains('@')
            && !text.contains(char::is_whitespace)
    })
}

/// Parts are prefixed with their length: no two lists share a digest.
fn digest(key: &[u8; KEY_LEN], parts: &[&[u8]]) -> [u8; KEY_LEN] {
    let mut mac = HmacSha256::new_from_slice(key).expect("any key length is accepted");
    for part in parts {
        mac.update(&(part.len() as u64).to_be_bytes());
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

pub fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

pub fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn mask(limit: Option<u64>) -> GroupMask {
        Substitution::new([7; 32]).group("customers.value", limit)
    }

    fn text(value: &str) -> String {
        match mask(None).apply(MaskKind::Dynamic, &Cell::Text(value.into())) {
            Cell::Text(text) => text,
            other => panic!("{other:?}"),
        }
    }

    fn number(kind: MaskKind, value: &str, limit: Option<u64>) -> String {
        match mask(limit).apply(kind, &Cell::Number(value.into())) {
            Cell::Number(text) => text,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn integers_are_permuted_within_their_number_of_digits() {
        for (low, high) in [(0u32, 9), (10, 99), (1000, 9999)] {
            let masked: HashSet<u32> = (low..=high)
                .map(|value| number(MaskKind::Integer, &value.to_string(), None))
                .map(|value| value.parse().unwrap())
                .collect();
            assert_eq!(masked.len() as u32, high - low + 1, "no collision");
            assert!(masked.iter().all(|value| (low..=high).contains(value)));
        }
        assert!(number(MaskKind::Integer, "-4521", None).starts_with('-'));
        for value in ["-1", "-5", "-9"] {
            assert_ne!(number(MaskKind::Integer, value, None), "-0");
        }
    }

    #[test]
    fn integers_fit_the_narrowest_column_of_the_group() {
        for value in 2_000_000_000u64..2_000_002_000 {
            let masked = number(MaskKind::Integer, &value.to_string(), Some(2_147_483_647));
            let masked: u64 = masked.parse().unwrap();
            assert!((1_000_000_000..=2_147_483_647).contains(&masked));
        }
        let max = number(
            MaskKind::Integer,
            &i64::MAX.to_string(),
            Some(i64::MAX as u64),
        );
        assert!(max.parse::<i64>().is_ok());
        // A wider column than the limit keeps its values apart from the others.
        let wide = number(MaskKind::Integer, "9000000000", Some(2_147_483_647));
        assert!(wide.parse::<u64>().unwrap() > 2_147_483_647);
        let huge = i128::MAX.to_string();
        assert!(
            number(MaskKind::Integer, &huge, None)
                .parse::<i128>()
                .is_ok()
        );
    }

    #[test]
    fn decimals_keep_their_scale_and_floats_their_type() {
        let masked = number(MaskKind::Decimal, "-1234.500", None);
        assert!(masked.starts_with('-') && masked.len() == 9 && &masked[5..6] == ".");
        assert_eq!(number(MaskKind::Decimal, "0.05", None).len(), 4);
        let salary = number(MaskKind::Dynamic, "45210.55", None);
        assert!(salary.contains('.') && salary.parse::<f64>().unwrap() >= 10_000.0);
        assert!(number(MaskKind::Float, "3.0", None).ends_with(".0"));
        assert_eq!(number(MaskKind::Float, "9.0e+999", None), "0.0");
    }

    #[test]
    fn dates_stay_dates_and_never_collide() {
        let origin = NaiveDate::from_ymd_opt(1990, 1, 1).unwrap();
        let masked: HashSet<String> = (0..3000)
            .map(|day| (origin + Duration::days(day)).to_string())
            .map(|day| text(&day))
            .collect();
        assert_eq!(masked.len(), 3000);
        assert!(
            masked
                .iter()
                .all(|day| NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok())
        );

        for (day, range) in [
            ("0044-03-15", 1..=9999),
            ("9999-12-31", 1..=9999),
            ("2261-02-03", 1678..=2261),
        ] {
            let year: i32 = text(day)[..4].parse().unwrap();
            assert!(text(day).len() == 10 && range.contains(&year), "{day}");
        }

        let stamp = text("1990-05-04T23:59:58.123+02:00");
        assert!(stamp.ends_with(".123+02:00") && stamp.as_bytes()[10] == b'T');
        assert_ne!(&stamp[..19], "1990-05-04T23:59:58");
        assert_eq!(text("1990-05-04 10:20").len(), 16);
        assert!(carries_mask(&Cell::Text(text("1990-05-04 was a Friday"))));
    }

    #[test]
    fn texts_keep_their_shape_and_carry_the_mark() {
        let email = text("alice@example.com");
        assert!(email.ends_with("@masked.invalid") && !email.contains("alice"));
        assert_eq!(text("Jean Dupont").split(' ').count(), 2);
        assert!(is_uuid(&text("0f8fad5b-d9cb-469f-a165-70867728950e")));
        let json = text(r#"{"phone":"0601020304"}"#);
        assert!(serde_json::from_str::<serde_json::Value>(&json).unwrap()["masked"].is_string());
        for value in [
            "alice@example.com",
            "Jean Dupont",
            "0601020304",
            "0f8fad5b-d9cb-469f-a165-70867728950e",
            r#"{"phone":"0601020304"}"#,
        ] {
            let masked = Cell::Text(format!("copied: {}", text(value)));
            assert!(carries_mask(&masked), "{value}");
            assert!(!carries_mask(&Cell::Text(value.into())), "{value}");
        }
        assert_eq!(text(""), "");
        let shortened = &text("Lyon")[..MASK_MARK.len() + 10];
        assert!(carries_mask(&Cell::Text(shortened.into())), "{shortened}");
        for word in ["a masked-ball in Venice", "masked-facade", "masked-"] {
            assert!(!carries_mask(&Cell::Text(word.into())), "{word}");
        }
    }

    #[test]
    fn blobs_carry_the_mark_too() {
        let masked = mask(None).apply(MaskKind::Blob, &Cell::Blob("00ff".into()));
        assert!(carries_mask(&masked));
        assert!(!carries_mask(&Cell::Blob("00ff".into())));
    }

    #[test]
    fn a_substitute_depends_on_the_key_and_on_the_group() {
        let value = Cell::Text("alice@example.com".into());
        let with = |key: u8, group: &str| {
            Substitution::new([key; 32])
                .group(group, None)
                .apply(MaskKind::Text, &value)
        };
        assert_eq!(with(1, "a"), with(1, "a"));
        assert_ne!(with(1, "a"), with(2, "a"));
        assert_ne!(with(1, "a"), with(1, "b"));

        let key = Substitution::new([9; 32]);
        assert_eq!(Substitution::from_hex(&key.to_hex()).unwrap().key, key.key);
        assert!(Substitution::from_hex("abc").is_none());
        assert!(!format!("{key:?}").contains("09"));
    }
}
