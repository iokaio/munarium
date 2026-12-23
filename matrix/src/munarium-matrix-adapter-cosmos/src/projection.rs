// SPDX-License-Identifier: Apache-2.0
use munarium_matrix_adapter::{ColumnShape, Result, SchemaFingerprint, TableShape};
use munarium_matrix_core::{Column, ColumnType, Refusal, Value};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attribute {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    nullable: bool,
    scale: Option<u32>,
}

impl Attribute {
    pub(crate) fn into_column(self) -> Result<Column> {
        if !super::attribute_name(&self.name) {
            return Err(Refusal::not_covered(
                "Cosmos DB projections require simple top-level attribute names",
            ));
        }
        let ty = match self.kind.as_str() {
            "bool" => ColumnType::Bool,
            "int64" => ColumnType::Int64,
            "decimal" => ColumnType::Decimal,
            "float64" => ColumnType::Float64,
            "string" => ColumnType::String,
            _ => {
                return Err(attribute_error(
                    &self.name,
                    "has an unmodelled declared type",
                ))
            }
        };
        match (ty, self.scale) {
            (ColumnType::Decimal, Some(scale)) if scale <= Decimal::MAX_SCALE => {}
            (ColumnType::Decimal, _) => {
                return Err(attribute_error(
                    &self.name,
                    "needs a decimal scale from 0 to 28",
                ));
            }
            (_, Some(_)) => {
                return Err(attribute_error(
                    &self.name,
                    "declares scale for a non-decimal type",
                ))
            }
            (_, None) => {}
        }
        let mut column = Column::new(&self.name, &self.name, ty);
        column.nullable = self.nullable;
        column.scale = self.scale;
        Ok(column)
    }
}

pub(crate) fn fingerprint(entity: &str, columns: &[Column]) -> SchemaFingerprint {
    let tables = vec![TableShape {
        name: entity.into(),
        columns: columns
            .iter()
            .map(|column| ColumnShape {
                name: column.name.clone(),
                source_type: match column.scale {
                    Some(scale) => format!("decimal(scale={scale})"),
                    None => column.ty.as_str().to_string(),
                },
                logical_type: Some(column.ty),
                nullable: column.nullable,
            })
            .collect(),
        row_security_enabled: false,
    }];
    SchemaFingerprint {
        fingerprint: SchemaFingerprint::compute(&tables),
        tables,
    }
}

pub(crate) fn attribute_error(name: &str, reason: &str) -> Refusal {
    Refusal::not_covered(format!("Cosmos DB attribute '{name}' {reason}"))
}

pub(crate) fn decode(raw: Option<&RawValue>, column: &Column) -> Result<Value> {
    let raw = raw
        .ok_or_else(|| attribute_error(&column.name, "is missing"))?
        .get();
    if raw == "null" && column.nullable {
        return Ok(Value::Null);
    }

    let value = match column.ty {
        ColumnType::Bool => serde_json::from_str::<bool>(raw).ok().map(Value::Bool),
        ColumnType::Int64 => raw.parse::<i64>().ok().map(Value::Int64),
        ColumnType::String => serde_json::from_str::<String>(raw).ok().map(Value::String),
        ColumnType::Float64 => serde_json::from_str::<f64>(raw)
            .ok()
            .filter(|number| number.is_finite())
            .map(Value::Float64),
        ColumnType::Decimal if raw.starts_with(|c: char| c.is_ascii_digit() || c == '-') => {
            let scale = column.scale.expect("declared decimal scale is validated");
            exact_decimal(raw, scale).map(|value| Value::Decimal { value, scale })
        }
        _ => None,
    };
    value.ok_or_else(|| attribute_error(&column.name, "does not match its declared type or scale"))
}

fn exact_decimal(raw: &str, scale: u32) -> Option<Decimal> {
    let (mantissa, exponent) = match raw.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (raw, 0),
    };
    let negative = mantissa.starts_with('-');
    let unsigned = mantissa.strip_prefix('-').unwrap_or(mantissa);
    let (whole, fractional) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = format!("{whole}{fractional}");
    let significant = digits.trim_start_matches('0');
    let normalized = significant.trim_end_matches('0');
    if normalized.is_empty() {
        return Decimal::try_from_i128_with_scale(0, scale).ok();
    }
    // Represent the number directly at the declared scale. Multiplication is
    // exact and checked, and extra fractional digits are refused before any
    // decimal operation could round them.
    let trailing = i64::try_from(significant.len() - normalized.len()).ok()?;
    let fraction_len = i64::try_from(fractional.len()).ok()?;
    let shift =
        u32::try_from(i64::from(scale) + i64::from(exponent) + trailing - fraction_len).ok()?;
    let mut coefficient = normalized.parse::<i128>().ok()?;
    if negative {
        coefficient = -coefficient;
    }
    let scaled = coefficient.checked_mul(10i128.checked_pow(shift)?)?;
    Decimal::try_from_i128_with_scale(scaled, scale).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_decimals_reject_rounding_and_overflow() {
        let raw = "0.1234567890123456789012345678";
        assert_eq!(exact_decimal(raw, 28).unwrap().to_string(), raw);
        assert_eq!(exact_decimal("120.00e-2", 4).unwrap().to_string(), "1.2000");
        assert_eq!(exact_decimal("45e3", 2).unwrap().to_string(), "45000.00");
        assert_eq!(
            exact_decimal("-0.00000000000000000000000000001e2", 27)
                .unwrap()
                .to_string(),
            "-0.000000000000000000000000001"
        );
        assert!(exact_decimal("0.1234567890123456789012345678", 27).is_none());
        assert!(exact_decimal("79228162514264337593543950335", 1).is_none());
        assert!(exact_decimal("1e-999999", 28).is_none());
    }
}
