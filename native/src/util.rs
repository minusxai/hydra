// Shared time, identity, hashing and JSON value helpers used across hub and worker.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

pub fn age_ms(at: i64, then: i64) -> u32 {
    at.saturating_sub(then).clamp(0, u32::MAX as i64) as u32
}

pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

pub fn json_digest(v: &Value) -> String {
    hex::encode(Sha256::digest(v.to_string().as_bytes()))
}

pub fn as_str(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

pub fn as_slice(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

pub fn as_f64(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

/// Whole numbers are written without a fraction.
pub fn num(v: f64) -> Value {
    if v.fract() == 0. {
        json!(v as i64)
    } else {
        json!(v)
    }
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(x) => !x.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => true,
    }
}

pub fn merge_object(dest: &mut Value, patch: Value) {
    if let Value::Object(obj) = patch {
        for (k, v) in obj {
            dest[k] = v;
        }
    }
}

pub fn valid_hex_lower(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub fn valid_uuid(v: &str) -> bool {
    v.len() == 36
        && v.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f' | b'-'))
}

pub fn valid_text(x: &str, max_utf16: usize) -> bool {
    !x.trim().is_empty() && !x.contains('\0') && x.encode_utf16().count() <= max_utf16
}
