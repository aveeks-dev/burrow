//! Values, plus the two byte encodings the storage layer needs:
//!
//! * key encoding: order-preserving, so the B+tree can compare keys with a
//!   plain byte comparison (memcmp) and composite keys still sort correctly.
//! * row encoding: compact, not order-preserving, used for table rows.

use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Value {
    Null,
    Int(i64),
    Text(String),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Total order used by ORDER BY, GROUP BY and indexes. Matches SQLite for
    /// the types we support: NULL < integers < text, text compared bytewise.
    pub fn total_cmp(&self, other: &Value) -> Ordering {
        match (self, other) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Less,
            (_, Value::Null) => Ordering::Greater,
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            (Value::Int(_), Value::Text(_)) => Ordering::Less,
            (Value::Text(_), Value::Int(_)) => Ordering::Greater,
            (Value::Text(a), Value::Text(b)) => a.as_bytes().cmp(b.as_bytes()),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => write!(f, "NULL"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Text(s) => write!(f, "{s}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Order-preserving key encoding
// ---------------------------------------------------------------------------

const KEY_NULL: u8 = 0x01;
const KEY_INT: u8 = 0x02;
const KEY_TEXT: u8 = 0x03;

/// Append `v` to `out` so that for any values a, b (and any suffixes),
/// `encode(a) ++ x  <  encode(b) ++ y`  whenever  `a < b` in `total_cmp`.
pub fn encode_key(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.push(KEY_NULL),
        Value::Int(i) => {
            out.push(KEY_INT);
            // Flip the sign bit so negative numbers sort before positive ones.
            out.extend_from_slice(&((*i as u64) ^ (1 << 63)).to_be_bytes());
        }
        Value::Text(s) => {
            out.push(KEY_TEXT);
            // 0x00 is escaped as 0x00 0xFF and the string ends with 0x00 0x00,
            // so a shorter string always sorts before its extensions.
            for &b in s.as_bytes() {
                out.push(b);
                if b == 0 {
                    out.push(0xFF);
                }
            }
            out.extend_from_slice(&[0, 0]);
        }
    }
}

pub fn encode_key_values(vals: &[Value]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 * vals.len());
    for v in vals {
        encode_key(v, &mut out);
    }
    out
}

/// Decode every value in an encoded key.
pub fn decode_key(mut buf: &[u8]) -> Result<Vec<Value>, String> {
    let mut vals = Vec::new();
    while !buf.is_empty() {
        let (v, rest) = decode_one_key(buf)?;
        vals.push(v);
        buf = rest;
    }
    Ok(vals)
}

fn decode_one_key(buf: &[u8]) -> Result<(Value, &[u8]), String> {
    match buf.first() {
        Some(&KEY_NULL) => Ok((Value::Null, &buf[1..])),
        Some(&KEY_INT) => {
            if buf.len() < 9 {
                return Err("truncated integer key".into());
            }
            let raw = u64::from_be_bytes(buf[1..9].try_into().unwrap()) ^ (1 << 63);
            Ok((Value::Int(raw as i64), &buf[9..]))
        }
        Some(&KEY_TEXT) => {
            let mut bytes = Vec::new();
            let mut i = 1;
            loop {
                match (buf.get(i), buf.get(i + 1)) {
                    (Some(0), Some(0)) => break,
                    (Some(0), Some(0xFF)) => {
                        bytes.push(0);
                        i += 2;
                    }
                    (Some(&b), _) if b != 0 => {
                        bytes.push(b);
                        i += 1;
                    }
                    _ => return Err("malformed text key".into()),
                }
            }
            let s = String::from_utf8(bytes).map_err(|_| "text key is not utf-8")?;
            Ok((Value::Text(s), &buf[i + 2..]))
        }
        _ => Err("unknown key tag".into()),
    }
}

// ---------------------------------------------------------------------------
// Row encoding
// ---------------------------------------------------------------------------

/// Rows are a column count followed by tagged values with varint lengths.
pub fn encode_row(vals: &[Value]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 * vals.len() + 2);
    put_varint(&mut out, vals.len() as u64);
    for v in vals {
        match v {
            Value::Null => out.push(0),
            Value::Int(i) => {
                out.push(1);
                // zigzag so small negative numbers stay small
                put_varint(&mut out, ((*i << 1) ^ (*i >> 63)) as u64);
            }
            Value::Text(s) => {
                out.push(2);
                put_varint(&mut out, s.len() as u64);
                out.extend_from_slice(s.as_bytes());
            }
        }
    }
    out
}

pub fn decode_row(buf: &[u8]) -> Result<Vec<Value>, String> {
    let mut pos = 0;
    let n = get_varint(buf, &mut pos)? as usize;
    let mut vals = Vec::with_capacity(n);
    for _ in 0..n {
        let tag = *buf.get(pos).ok_or("truncated row")?;
        pos += 1;
        vals.push(match tag {
            0 => Value::Null,
            1 => {
                let z = get_varint(buf, &mut pos)?;
                Value::Int(((z >> 1) as i64) ^ -((z & 1) as i64))
            }
            2 => {
                let len = get_varint(buf, &mut pos)? as usize;
                let end = pos
                    .checked_add(len)
                    .filter(|&e| e <= buf.len())
                    .ok_or("truncated text")?;
                let s = std::str::from_utf8(&buf[pos..end]).map_err(|_| "row text is not utf-8")?;
                pos = end;
                Value::Text(s.to_string())
            }
            _ => return Err("unknown row tag".into()),
        });
    }
    Ok(vals)
}

pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub fn get_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let b = *buf.get(*pos).ok_or("truncated varint")?;
        *pos += 1;
        if shift >= 64 {
            return Err("varint too long".into());
        }
        v |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
        shift += 7;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    fn random_value(r: &mut Rng) -> Value {
        match r.below(3) {
            0 => Value::Null,
            1 => Value::Int(match r.below(4) {
                0 => i64::MIN + r.below(3) as i64,
                1 => i64::MAX - r.below(3) as i64,
                _ => r.range(-1000, 1000),
            }),
            _ => {
                let len = r.below(5) as usize;
                let s: String = (0..len)
                    .map(|_| [b'\0', b'a', b'b', 0x7f][r.below(4) as usize] as char)
                    .collect();
                Value::Text(s)
            }
        }
    }

    #[test]
    fn key_encoding_preserves_order() {
        let mut r = Rng::new(7);
        for _ in 0..20_000 {
            let a: Vec<Value> = (0..1 + r.below(3)).map(|_| random_value(&mut r)).collect();
            let b: Vec<Value> = (0..1 + r.below(3)).map(|_| random_value(&mut r)).collect();
            let expected = a
                .iter()
                .zip(&b)
                .map(|(x, y)| x.total_cmp(y))
                .find(|o| o.is_ne())
                .unwrap_or(a.len().cmp(&b.len()));
            let (ea, eb) = (encode_key_values(&a), encode_key_values(&b));
            assert_eq!(ea.cmp(&eb), expected, "{a:?} vs {b:?}");
            assert_eq!(decode_key(&ea).unwrap(), a);
        }
    }

    #[test]
    fn rows_round_trip() {
        let mut r = Rng::new(9);
        for _ in 0..5_000 {
            let row: Vec<Value> = (0..r.below(6)).map(|_| random_value(&mut r)).collect();
            assert_eq!(decode_row(&encode_row(&row)).unwrap(), row);
        }
    }
}
