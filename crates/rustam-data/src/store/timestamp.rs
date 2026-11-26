use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Deserializer};

pub fn parse(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    if let Some(ms) = value.as_i64() { return Utc.timestamp_millis_opt(ms).single(); }
    value.as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|v| v.with_timezone(&Utc))
}

pub fn deserialize_millis_or_iso<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    parse(&value).ok_or_else(|| serde::de::Error::custom("invalid timestamp"))
}

/// A time in milliseconds since the epoch as `parse` reads it, or `None` for a missing or unreadable value: a field
/// that only adds to a record (`nameSince`) never makes the record itself unreadable.
pub fn deserialize_lenient_millis<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let opt = Option::<serde_json::Value>::deserialize(d)?;
    Ok(opt.as_ref().and_then(parse).map(|t| t.timestamp_millis()))
}

pub fn deserialize_lenient_opt<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
    let opt = Option::<serde_json::Value>::deserialize(d)?;
    Ok(opt.as_ref().and_then(parse).unwrap_or_else(|| Utc.timestamp_opt(0, 0).single().unwrap()))
}
