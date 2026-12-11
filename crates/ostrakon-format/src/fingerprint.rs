//! Record fingerprints: SHA-256 over the RFC 8785 (JCS) canonical form of a
//! record's data after platform-specific volatile values are removed.

use serde_json::Value;
use serde_json::value::RawValue;

use crate::Error;
use crate::Result;
use crate::sha::sha256_hex;

/// Platform hook that strips volatile values before fingerprinting.
pub trait Normalizer: Send + Sync {
    /// Algorithm label stored in `fp_alg`, e.g. `jcs-sha256/discord-v1`.
    fn alg(&self) -> &str;
    /// Remove volatile values from `value` in place.
    fn normalize(&self, record_type: &str, value: &mut Value);
}

/// A normalizer that changes nothing (`jcs-sha256/none`).
#[derive(Debug, Default, Clone, Copy)]
pub struct Identity;

impl Normalizer for Identity {
    fn alg(&self) -> &str {
        "jcs-sha256/none"
    }
    fn normalize(&self, _record_type: &str, _value: &mut Value) {}
}

/// Compute the fingerprint of `data` for a record of `record_type`.
pub fn fingerprint(
    normalizer: &dyn Normalizer,
    record_type: &str,
    data: &RawValue,
) -> Result<String> {
    let mut value: Value =
        serde_json::from_str(data.get()).map_err(|e| Error::json("fingerprint parse", e))?;
    normalizer.normalize(record_type, &mut value);
    let mut canonical = String::new();
    canonicalize(&value, &mut canonical)?;
    Ok(sha256_hex(canonical.as_bytes()))
}

/// RFC 8785 canonical form, except that a number token that is an integer
/// literal (`-?(0|[1-9][0-9]*)`) is written as its exact digits (`-0` as `0`),
/// so ids beyond ±2^53 are not rounded (FORMAT.md §5.2). Object keys are
/// sorted by UTF-16 code units; for duplicate keys the last occurrence wins.
pub fn canonicalize(value: &Value, out: &mut String) -> Result<()> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            // With serde_json's `arbitrary_precision`, this is the source token.
            let token = n.to_string();
            if is_integer_token(&token) {
                out.push_str(if token == "-0" { "0" } else { &token });
            } else {
                let f: f64 = token
                    .parse()
                    .map_err(|_| Error::Invalid(format!("number token {token}")))?;
                let s = serde_jcs::to_string(&f).map_err(|e| Error::json("JCS number", e))?;
                out.push_str(&s);
            }
        },
        Value::String(s) => {
            let s = serde_json::to_string(s).map_err(|e| Error::json("JCS string", e))?;
            out.push_str(&s);
        },
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonicalize(v, out)?;
            }
            out.push(']');
        },
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            out.push('{');
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let k = serde_json::to_string(k).map_err(|e| Error::json("JCS key", e))?;
                out.push_str(&k);
                out.push(':');
                canonicalize(v, out)?;
            }
            out.push('}');
        },
    }
    Ok(())
}

fn is_integer_token(t: &str) -> bool {
    let digits = t.strip_prefix('-').unwrap_or(t);
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'))
}

/// Visit every string value in `value` (not object keys), allowing mutation.
pub fn for_each_string_mut(value: &mut Value, f: &mut dyn FnMut(&mut String)) {
    match value {
        Value::String(s) => f(s),
        Value::Array(items) => items.iter_mut().for_each(|v| for_each_string_mut(v, f)),
        Value::Object(map) => map.values_mut().for_each(|v| for_each_string_mut(v, f)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(s: &str) -> Result<Box<RawValue>> {
        RawValue::from_string(s.to_owned()).map_err(|e| Error::json("test", e))
    }

    #[test]
    fn key_order_and_whitespace_do_not_matter() -> Result<()> {
        let a = fingerprint(
            &Identity,
            "t",
            &raw(r#"{"b":1,"a":[1,2,{"z":null,"y":"s"}]}"#)?,
        )?;
        let b = fingerprint(
            &Identity,
            "t",
            &raw(r#"{ "a" : [1,2,{"y":"s","z":null}], "b" : 1 }"#)?,
        )?;
        assert_eq!(a, b);
        let c = fingerprint(
            &Identity,
            "t",
            &raw(r#"{"b":2,"a":[1,2,{"z":null,"y":"s"}]}"#)?,
        )?;
        assert_ne!(a, c);
        Ok(())
    }

    #[test]
    fn canonical_form_matches_rfc8785_examples_and_keeps_big_ints() -> Result<()> {
        let v: Value = serde_json::from_str(
            r#"{"b":[1.0,1e30,-0.0,"\u0001é"],"a":9009964505400173,"\u20ac":1,"\ud83d\ude00":2}"#,
        )
        .map_err(|e| Error::json("t", e))?;
        let mut out = String::new();
        canonicalize(&v, &mut out)?;
        assert_eq!(
            out,
            "{\"a\":9009964505400173,\"b\":[1,1e+30,0,\"\\u0001é\"],\"€\":1,\"😀\":2}"
        );
        Ok(())
    }

    #[test]
    fn huge_integers_are_exact_and_float_forms_follow_jcs() -> Result<()> {
        let v: Value = serde_json::from_str(r#"[123456789012345678901234567890,-0,1.0,1e2,0.1]"#)
            .map_err(|e| Error::json("t", e))?;
        let mut out = String::new();
        canonicalize(&v, &mut out)?;
        assert_eq!(out, "[123456789012345678901234567890,0,1,100,0.1]");
        Ok(())
    }
}
