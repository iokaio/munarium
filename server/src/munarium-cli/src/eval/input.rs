// SPDX-License-Identifier: Apache-2.0
//! Reject repeated JSON members before serde_json can silently keep the
//! last one, including duplicate questions or expectations within a case.
use super::Result;
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::{collections::BTreeSet, fmt};

struct Unique;
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        d.deserialize_any(Unique)
    }
}
impl<'de> Visitor<'de> for Unique {
    type Value = Self;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON with unique member names")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self, A::Error> {
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key) {
                return Err(A::Error::custom("duplicate member"));
            }
            map.next_value::<Unique>()?;
        }
        Ok(self)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Self, A::Error> {
        while seq.next_element::<Unique>()?.is_some() {}
        Ok(self)
    }
    fn visit_unit<E>(self) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> std::result::Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> std::result::Result<Self, E> {
        Ok(self)
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice::<Unique>(bytes).map_err(|_| "invalid JSON or duplicate member")?;
    serde_json::from_slice(bytes).map_err(|_| "invalid JSON".into())
}

// Check decoded fields, including references, before any record is written.
pub(super) fn check_credential(value: &Value) -> Result<()> {
    fn contains(value: &Value, token: &str) -> bool {
        match value {
            Value::String(s) => s.contains(token),
            Value::Array(a) => a.iter().any(|v| contains(v, token)),
            Value::Object(m) => m
                .iter()
                .any(|(k, v)| k.contains(token) || contains(v, token)),
            _ => false,
        }
    }
    if std::env::var("MUNARIUMCTL_TOKEN")
        .is_ok_and(|token| !token.is_empty() && contains(value, &token))
    {
        return Err("credential in evaluation data".into());
    }
    Ok(())
}
