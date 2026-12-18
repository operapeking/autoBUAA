use chrono::{DateTime, FixedOffset, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use serde_json::Value;

pub type Time = DateTime<Utc>;

pub fn now() -> Time {
    Utc::now()
}

/// Business time zone.
pub fn tz() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("valid UTC+8 offset")
}

pub fn now_sh() -> DateTime<FixedOffset> {
    now().with_timezone(&tz())
}

pub fn fmt_sh(t: Time, format: &str) -> String {
    t.with_timezone(&tz()).format(format).to_string()
}

/// API timestamps in Shanghai time.
pub fn iso(t: Option<Time>) -> Option<String> {
    t.map(|t| t.with_timezone(&tz()).to_rfc3339_opts(SecondsFormat::Secs, false))
}

/// Parse a naive Shanghai date-time with the first matching format.
pub fn parse_sh(value: &str, formats: &[&str]) -> Option<Time> {
    let text = value.trim();
    let text = text.get(..19).unwrap_or(text);
    let naive = formats.iter().find_map(|f| NaiveDateTime::parse_from_str(text, f).ok())?;
    Some(tz().from_local_datetime(&naive).single()?.with_timezone(&Utc))
}

pub fn epoch(t: Time) -> i64 {
    t.timestamp_millis()
}

pub fn from_epoch(v: Option<i64>) -> Option<Time> {
    v.and_then(DateTime::from_timestamp_millis)
}

/// Stringify loosely typed upstream values, treating empty and zero values as empty.
pub fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.as_f64() != Some(0.0) => n.to_string(),
        Some(Value::Bool(true)) => "True".into(),
        _ => String::new(),
    }
}

pub fn opt_text(v: Option<&Value>) -> Option<String> {
    Some(text(v)).filter(|s| !s.is_empty())
}

/// Lenient integer parsing for upstream fields (bools and blanks are None).
pub fn parse_int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        _ => false,
    }
}

pub fn random_hex(length: usize) -> String {
    let mut buf = vec![0u8; length];
    rand::fill(&mut buf[..]);
    hex::encode(buf)
}
