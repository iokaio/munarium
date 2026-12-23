// SPDX-License-Identifier: Apache-2.0
use base64::{engine::general_purpose::STANDARD, Engine as _};
use munarium_matrix_adapter::Result;
use munarium_matrix_core::{Column, ColumnType, Refusal, Value};
use rust_decimal::{prelude::ToPrimitive, Decimal};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[allow(clippy::upper_case_acronyms)]
pub enum AttributeKind {
    S,
    N,
    B,
    BOOL,
    NULL,
    M,
    L,
    SS,
    NS,
    BS,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Attribute {
    pub kind: AttributeKind,
    pub column: Column,
}

pub(crate) type Item = BTreeMap<String, Json>;

/// Encode one typed parameter as a DynamoDB AttributeValue. No parameter is
/// interpolated into the PartiQL statement. Values with no exact mapping are
/// refused instead of being rounded or converted to an unrelated type.
pub fn partiql_parameter(value: &Value) -> Result<Json> {
    use serde_json::json;
    match value {
        Value::Null => Ok(json!({"NULL": true})),
        Value::Bool(v) => Ok(json!({"BOOL": v})),
        Value::Int64(v) => Ok(json!({"N": v.to_string()})),
        Value::Decimal { value, scale } => {
            if *scale > Decimal::MAX_SCALE {
                return Err(Refusal::not_covered(
                    "DynamoDB parameter has an invalid decimal scale",
                ));
            }
            let mut exact = *value;
            exact.rescale(*scale);
            if exact != *value || exact.scale() != *scale {
                return Err(Refusal::not_covered(
                    "DynamoDB parameter would lose decimal precision",
                ));
            }
            Ok(json!({"N": exact.to_string()}))
        }
        Value::String(v) => Ok(json!({"S": v})),
        Value::Bytes(v) => Ok(json!({"B": STANDARD.encode(v)})),
        Value::Date(_) => Ok(json!({"S": value.canonical_text()})),
        Value::TimestampTz(timestamp) if timestamp.timestamp_subsec_nanos() % 1_000 == 0 => {
            Ok(json!({"S": value.canonical_text()}))
        }
        _ => Err(Refusal::not_covered(
            "parameter type is not supported by DynamoDB PartiQL",
        )),
    }
}

impl Attribute {
    pub(crate) fn valid(&self) -> bool {
        use AttributeKind::*;
        use ColumnType::*;
        let column = &self.column;
        let is_array = |expected| column.ty == Array && column.element_type == Some(expected);
        let mapping = match self.kind {
            S => matches!(column.ty, String | TimestampTz),
            N => matches!(column.ty, Decimal | Int64),
            B => column.ty == Bytes,
            BOOL => column.ty == Bool,
            NULL => column.nullable,
            M => column.ty == Json,
            L => column.ty == Json,
            SS => is_array(String),
            NS => is_array(Decimal) || is_array(Int64),
            BS => is_array(Bytes),
        };
        let decimal = column.ty == Decimal || column.element_type == Some(Decimal);
        mapping
            && column.name.len() < 65_536
            && !column.name.is_empty()
            && !column.id.is_empty()
            && (column.ty == Array) == column.element_type.is_some()
            && decimal == column.scale.is_some()
            && column
                .scale
                .is_none_or(|scale| scale <= rust_decimal::Decimal::MAX_SCALE)
    }

    pub(crate) fn decode(&self, item: &Item) -> Result<Value> {
        let name = &self.column.name;
        let raw = item.get(name);
        if raw.is_none() || raw.is_some_and(|raw| tagged(raw) == Some(("NULL", &Json::Bool(true))))
        {
            return if self.column.nullable {
                Ok(Value::Null)
            } else {
                Err(Refusal::schema_drift(format!(
                    "attribute '{name}' is required"
                )))
            };
        }
        let value = raw
            .and_then(tagged)
            .filter(|(tag, _)| *tag == self.kind.tag())
            .and_then(|(_, value)| self.decode_payload(value));
        value.ok_or_else(|| {
            Refusal::schema_drift(format!(
                "attribute '{name}' cannot be represented exactly as {} ({})",
                self.column.ty,
                self.kind.tag()
            ))
        })
    }

    fn decode_payload(&self, raw: &Json) -> Option<Value> {
        use AttributeKind::*;
        match self.kind {
            S if self.column.ty == ColumnType::TimestampTz => {
                Some(Value::TimestampTz(timestamp(raw.as_str()?)?))
            }
            S => Some(Value::String(raw.as_str()?.into())),
            N => number_at(raw.as_str()?, self.column.ty, self.column.scale),
            B => Some(Value::Bytes(STANDARD.decode(raw.as_str()?).ok()?)),
            BOOL => Some(Value::Bool(raw.as_bool()?)),
            NULL => None,
            M | L => Some(Value::Json(document(self.kind.tag(), raw)?)),
            SS | NS | BS => {
                let element_type = self.column.element_type?;
                let mut items: Vec<_> = raw
                    .as_array()?
                    .iter()
                    .map(|raw| {
                        let s = raw.as_str()?;
                        match self.kind {
                            SS => Some(Value::String(s.into())),
                            NS => number_at(s, element_type, self.column.scale),
                            BS => Some(Value::Bytes(STANDARD.decode(s).ok()?)),
                            _ => unreachable!(),
                        }
                    })
                    .collect::<Option<_>>()?;
                items.sort_by_cached_key(Value::canonical_text);
                if items.is_empty() || items.windows(2).any(|pair| pair[0] == pair[1]) {
                    return None;
                }
                Some(Value::Array {
                    element_type,
                    items,
                })
            }
        }
    }
}

impl AttributeKind {
    pub(crate) fn tag(self) -> &'static str {
        use AttributeKind::*;
        match self {
            S => "S",
            N => "N",
            B => "B",
            BOOL => "BOOL",
            NULL => "NULL",
            M => "M",
            L => "L",
            SS => "SS",
            NS => "NS",
            BS => "BS",
        }
    }
}

pub(crate) fn tagged(value: &Json) -> Option<(&str, &Json)> {
    let map = value.as_object()?;
    if map.len() != 1 {
        return None;
    }
    map.iter().next().map(|(tag, value)| (tag.as_str(), value))
}

fn number_at(raw: &str, ty: ColumnType, scale: Option<u32>) -> Option<Value> {
    let value = decimal(raw)?;
    match ty {
        ColumnType::Int64 if value.fract().is_zero() => Some(Value::Int64(value.to_i64()?)),
        ColumnType::Decimal => {
            let scale = scale?;
            let mut scaled = value;
            scaled.rescale(scale);
            (scaled == value && scaled.scale() == scale).then_some(Value::Decimal {
                value: scaled,
                scale,
            })
        }
        _ => None,
    }
}

/// Normalize the exponent and trailing zeroes before entering Decimal's
/// narrower coefficient/scale range. Its lossy constructors are unsuitable.
pub(crate) fn decimal(raw: &str) -> Option<Decimal> {
    let (negative, coefficient, power) = number_parts(raw)?;
    let scale = u32::try_from(power.saturating_neg().max(0)).ok()?;
    let mut integer = coefficient.parse::<i128>().ok()?;
    if negative {
        integer = -integer;
    }
    if power > 0 {
        integer = integer.checked_mul(10_i128.checked_pow(power as u32)?)?;
    }
    Decimal::try_from_i128_with_scale(integer, scale).ok()
}

pub(crate) fn timestamp(raw: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let parsed = chrono::DateTime::parse_from_rfc3339(raw).ok()?.to_utc();
    (raw.len() == 27 && timestamp_text(parsed) == raw).then_some(parsed)
}

pub(crate) fn timestamp_text(value: chrono::DateTime<chrono::Utc>) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

fn number_parts(raw: &str) -> Option<(bool, String, i32)> {
    let (mantissa, exponent) = match raw.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().ok()?),
        None => (raw, 0),
    };
    let (sign, unsigned) = match mantissa.as_bytes().first()? {
        b'-' | b'+' => mantissa.split_at(1),
        _ => ("", mantissa),
    };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if unsigned == "."
        || unsigned.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Some((false, "0".into(), 0));
    }
    let coefficient = significant.trim_end_matches('0');
    if coefficient.len() > 38 {
        return None;
    }
    let power = i32::try_from(significant.len() - coefficient.len())
        .ok()?
        .checked_sub(i32::try_from(fraction.len()).ok()?)?
        .checked_add(exponent)?;
    Some((sign == "-", coefficient.into(), power))
}

fn document_number(raw: &str) -> Option<String> {
    let (negative, mut digits, power) = number_parts(raw)?;
    let point = i32::try_from(digits.len()).ok()?.checked_add(power)?;
    if !(-129..=126).contains(&point) {
        return None;
    }
    if point <= 0 {
        digits = format!("0.{}{digits}", "0".repeat((-point) as usize));
    } else if power < 0 {
        digits.insert(point as usize, '.');
    } else {
        digits.extend(std::iter::repeat_n('0', power as usize));
    }
    if negative {
        digits.insert(0, '-');
    }
    Some(digits)
}

// Nested documents retain DynamoDB tags so numbers, binary, lists and sets
// stay distinguishable in canon@1 JSON. Normalize unordered sets before hashing.
fn document(tag: &str, value: &Json) -> Option<Json> {
    let normalize = |value: &Json| {
        let (tag, payload) = tagged(value)?;
        Some(serde_json::json!({tag: document(tag, payload)?}))
    };
    match tag {
        "S" => Some(Json::from(value.as_str()?)),
        "N" => Some(Json::from(document_number(value.as_str()?)?)),
        "B" => Some(Json::from(
            STANDARD.encode(STANDARD.decode(value.as_str()?).ok()?),
        )),
        "BOOL" => Some(Json::from(value.as_bool()?)),
        "NULL" if value == &Json::Bool(true) => Some(value.clone()),
        "M" => Some(Json::Object(
            value
                .as_object()?
                .iter()
                .map(|(name, raw)| Some((name.clone(), normalize(raw)?)))
                .collect::<Option<_>>()?,
        )),
        "L" => Some(Json::Array(
            value
                .as_array()?
                .iter()
                .map(normalize)
                .collect::<Option<_>>()?,
        )),
        "SS" | "NS" | "BS" => {
            let mut items = value
                .as_array()?
                .iter()
                .map(|value| document(&tag[..1], value))
                .collect::<Option<Vec<_>>>()?;
            items.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            if items.is_empty() || items.windows(2).any(|pair| pair[0] == pair[1]) {
                return None;
            }
            Some(Json::Array(items))
        }
        _ => None,
    }
}

#[cfg(test)]
mod parameter_tests {
    use super::*;
    use serde_json::json;
    use std::str::FromStr;

    #[test]
    fn encodes_typed_values_without_interpolating_them() {
        let injection = "x' OR true; DELETE FROM Accounts";
        assert_eq!(
            partiql_parameter(&Value::String(injection.into())).unwrap(),
            json!({"S": injection})
        );
        assert_eq!(
            partiql_parameter(&Value::Int64(-42)).unwrap(),
            json!({"N": "-42"})
        );
        assert_eq!(
            partiql_parameter(&Value::Bytes(vec![0, 255])).unwrap(),
            json!({"B": "AP8="})
        );
        assert_eq!(
            partiql_parameter(&Value::Null).unwrap(),
            json!({"NULL": true})
        );
        assert_eq!(
            partiql_parameter(&Value::Decimal {
                value: Decimal::from_str("1.5").unwrap(),
                scale: 2
            })
            .unwrap(),
            json!({"N": "1.50"})
        );
    }

    #[test]
    fn refuses_lossy_or_unsupported_values() {
        assert!(partiql_parameter(&Value::Decimal {
            value: Decimal::from_str("1.234").unwrap(),
            scale: 2
        })
        .is_err());
        assert!(partiql_parameter(&Value::Float64(1.5)).is_err());
        let timestamp = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00.123456789Z")
            .unwrap()
            .to_utc();
        assert!(partiql_parameter(&Value::TimestampTz(timestamp)).is_err());
    }
}
