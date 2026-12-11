//! The record envelope: one JSON object per line wrapping verbatim platform data.

use jiff::Timestamp;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::ENVELOPE_VERSION;
use crate::Error;
use crate::Result;
use crate::fingerprint::Normalizer;
use crate::fingerprint::fingerprint;
use crate::sha::sha256_hex;

/// A record envelope (FORMAT.md §5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    /// Envelope version.
    pub v: u32,
    /// Record type, e.g. `discord.message`.
    #[serde(rename = "type")]
    pub record_type: String,
    /// Identity of the observed thing.
    pub key: String,
    /// When the observation was made (written as `YYYY-MM-DDTHH:MM:SS.ffffffZ`).
    #[serde(with = "fixed_ts")]
    pub observed_at: Timestamp,
    /// Provenance (free-form object).
    pub source: Value,
    /// SHA-256 of the exact `data` bytes.
    pub raw_sha256: String,
    /// Canonical fingerprint of `data`.
    pub fingerprint: String,
    /// Fingerprint algorithm label.
    pub fp_alg: String,
    /// True if insignificant whitespace containing line breaks was removed from `data`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ws_normalized: bool,
    /// The verbatim payload.
    pub data: Box<RawValue>,
}

/// Identity of an observation: `(type, key, fingerprint)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Identity {
    /// Record type.
    pub record_type: String,
    /// Record key.
    pub key: String,
    /// Fingerprint.
    pub fingerprint: String,
}

impl Envelope {
    /// Build an envelope around `data`, computing hashes with `normalizer`.
    pub fn new(
        normalizer: &dyn Normalizer,
        record_type: impl Into<String>,
        key: impl Into<String>,
        observed_at: Timestamp,
        source: Value,
        data: Box<RawValue>,
    ) -> Result<Self> {
        let record_type = record_type.into();
        let (data, ws_normalized) = if data.get().contains(['\n', '\r']) {
            let min = strip_insignificant_whitespace(data.get());
            let raw = RawValue::from_string(min).map_err(|e| Error::json("whitespace strip", e))?;
            (raw, true)
        } else {
            (data, false)
        };
        let raw_sha256 = sha256_hex(data.get().as_bytes());
        // Data that cannot be canonicalised (e.g. lone UTF-16 surrogate
        // escapes) is still archived; its fingerprint falls back to the raw hash.
        let (fingerprint, fp_alg) = match fingerprint(normalizer, &record_type, &data) {
            Ok(f) => (f, normalizer.alg().to_owned()),
            Err(_) => (raw_sha256.clone(), RAW_FP_ALG.to_owned()),
        };
        Ok(Self {
            v: ENVELOPE_VERSION,
            raw_sha256,
            fingerprint,
            fp_alg,
            record_type,
            key: key.into(),
            observed_at,
            source,
            ws_normalized,
            data,
        })
    }

    /// Build an envelope from a serialisable value (for records the tool itself authors).
    pub fn from_value<T: Serialize>(
        normalizer: &dyn Normalizer,
        record_type: impl Into<String>,
        key: impl Into<String>,
        observed_at: Timestamp,
        source: Value,
        data: &T,
    ) -> Result<Self> {
        let raw =
            serde_json::value::to_raw_value(data).map_err(|e| Error::json("record data", e))?;
        Self::new(normalizer, record_type, key, observed_at, source, raw)
    }

    /// This record's identity.
    pub fn identity(&self) -> Identity {
        Identity {
            record_type: self.record_type.clone(),
            key: self.key.clone(),
            fingerprint: self.fingerprint.clone(),
        }
    }

    /// Serialise as one JSONL line (without the trailing newline).
    pub fn to_line(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|e| Error::json("envelope serialise", e))
    }

    /// Parse one JSONL line. A well-formed line with an envelope version this
    /// reader does not know yields [`Error::UnsupportedVersion`], which
    /// readers skip and report rather than treat as corruption (FORMAT.md §10).
    pub fn from_line(line: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct V {
            v: u32,
        }
        let v: V = serde_json::from_str(line).map_err(|e| Error::json("envelope parse", e))?;
        if v.v != ENVELOPE_VERSION {
            return Err(Error::UnsupportedVersion(format!("envelope v{}", v.v)));
        }
        let env: Self = serde_json::from_str(line).map_err(|e| Error::json("envelope parse", e))?;
        // Accept only lines this reader can write back byte for byte: an
        // envelope field it does not know (added by a newer writer without a
        // version bump, which FORMAT.md forbids) or any other difference is
        // skipped and reported instead of being silently dropped on reseal.
        if env.to_line()? != line.trim_end_matches(['\n', '\r']) {
            return Err(Error::UnsupportedVersion(
                "envelope v1 with fields or formatting this reader does not know".into(),
            ));
        }
        Ok(env)
    }

    /// Check that `raw_sha256` matches the data bytes.
    pub fn verify_raw(&self) -> Result<()> {
        let actual = sha256_hex(self.data.get().as_bytes());
        if actual == self.raw_sha256 {
            Ok(())
        } else {
            Err(Error::Integrity(format!(
                "record {} {}: raw_sha256 {} != computed {}",
                self.record_type, self.key, self.raw_sha256, actual
            )))
        }
    }

    /// Deserialise `data` into `T`.
    pub fn data_as<'a, T: Deserialize<'a>>(&'a self) -> Result<T> {
        serde_json::from_str(self.data.get())
            .map_err(|e| Error::json(format!("data of {}", self.key), e))
    }
}

/// `fp_alg` used when data cannot be canonicalised: fingerprint = `raw_sha256`.
pub const RAW_FP_ALG: &str = "raw-sha256";

/// Format a timestamp the way envelopes store it: RFC 3339, UTC, exactly six
/// fractional digits, so the strings sort chronologically.
pub fn format_ts(t: Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

pub(crate) mod fixed_ts {
    use jiff::Timestamp;
    use serde::Deserialize;
    use serde::Deserializer;
    use serde::Serializer;

    pub fn serialize<S: Serializer>(t: &Timestamp, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::format_ts(*t))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Timestamp, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Remove JSON whitespace outside string literals.
pub fn strip_insignificant_whitespace(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut in_str = false;
    let mut escaped = false;
    for c in json.chars() {
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if !matches!(c, ' ' | '\t' | '\n' | '\r') {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fingerprint::Identity as Noop;

    #[test]
    fn data_is_verbatim_and_round_trips() -> Result<()> {
        let raw = RawValue::from_string(r#"{"z":1,"a":"x y","n":1.50}"#.to_owned())
            .map_err(|e| Error::json("t", e))?;
        let env = Envelope::new(
            &Noop,
            "t.x",
            "k",
            Timestamp::UNIX_EPOCH,
            serde_json::json!({}),
            raw,
        )?;
        let line = env.to_line()?;
        assert!(line.contains(r#""data":{"z":1,"a":"x y","n":1.50}"#));
        let back = Envelope::from_line(&line)?;
        back.verify_raw()?;
        assert_eq!(back.data.get(), r#"{"z":1,"a":"x y","n":1.50}"#);
        assert!(!back.ws_normalized);
        Ok(())
    }

    #[test]
    fn timestamps_have_fixed_width_and_bad_unicode_still_archives() -> Result<()> {
        let t: Timestamp = "2026-12-06T12:00:00.1Z"
            .parse()
            .map_err(|_| Error::Invalid("ts".into()))?;
        assert_eq!(format_ts(t), "2026-12-06T12:00:00.100000Z");
        let raw = RawValue::from_string(r#"{"s":"\ud800"}"#.to_owned())
            .map_err(|e| Error::json("t", e))?;
        let env = Envelope::new(&Noop, "t.x", "k", t, serde_json::json!({}), raw)?;
        assert_eq!(env.fp_alg, RAW_FP_ALG);
        assert_eq!(env.fingerprint, env.raw_sha256);
        let line = env.to_line()?;
        assert!(line.contains(r#""observed_at":"2026-12-06T12:00:00.100000Z""#));
        assert!(line.ends_with(r#""data":{"s":"\ud800"}}"#), "{line}");
        Envelope::from_line(&line)?.verify_raw()?;
        Ok(())
    }

    #[test]
    fn unknown_envelope_version_is_distinct_from_corruption() {
        let r = Envelope::from_line(r#"{"v":2,"anything":1}"#);
        assert!(matches!(r, Err(Error::UnsupportedVersion(_))));
        assert!(matches!(
            Envelope::from_line("{not json"),
            Err(Error::Json { .. })
        ));
    }

    #[test]
    fn newlines_are_stripped_outside_strings_only() -> Result<()> {
        let raw = RawValue::from_string("{\n  \"a\": \"line\\nbreak  kept\"\r\n}".to_owned())
            .map_err(|e| Error::json("t", e))?;
        let env = Envelope::new(
            &Noop,
            "t.x",
            "k",
            Timestamp::UNIX_EPOCH,
            serde_json::json!({}),
            raw,
        )?;
        assert!(env.ws_normalized);
        assert_eq!(env.data.get(), r#"{"a":"line\nbreak  kept"}"#);
        assert!(!env.to_line()?.contains('\n'));
        Ok(())
    }
}
