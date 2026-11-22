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

pub fn deserialize_lenient_opt<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
    let opt = Option::<serde_json::Value>::deserialize(d)?;
    Ok(opt.as_ref().and_then(parse).unwrap_or_else(|| Utc.timestamp_opt(0, 0).single().unwrap()))
}
