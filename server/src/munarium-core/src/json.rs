// SPDX-License-Identifier: Apache-2.0
//! Decodes JSON at a storage boundary without losing literal object keys.
//!
//! `serde_json::Value` gives a special meaning to its private number and
//! raw-value marker keys when Cargo feature unification enables those
//! features. This decoder keeps such keys as ordinary text.
//!
//! `munarium_api_types::json` holds the same decoder for the wire types. That
//! crate is published and may not depend on this one, and a store may not
//! depend on the wire types. A test in `munarium-api-conv` fails when the two
//! copies differ, so change them together.

pub use decoder::LiteralValue;

// The nested module keeps the indentation of the other copy, so the test can
// compare the text exactly.
mod decoder {
    use serde::de::{
        DeserializeSeed, EnumAccess, Error, MapAccess, SeqAccess, VariantAccess, Visitor,
    };
    use serde::{Deserialize, Deserializer, Serialize};
    use serde_json::{Map, Number, Value};
    use std::fmt;

    /// A JSON value for deserialization at JSON/JSONB boundaries. Serialization
    /// remains ordinary JSON; no new persisted format or marker is introduced.
    #[derive(Debug, Clone, Serialize)]
    #[serde(transparent)]
    pub struct LiteralValue(pub Value);

    impl<'de> Deserialize<'de> for LiteralValue {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            ValueVisitor(0).deserialize(deserializer).map(Self)
        }
    }

    struct ValueVisitor(usize);

    impl<'de> DeserializeSeed<'de> for ValueVisitor {
        type Value = Value;

        fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
            if self.0 >= 128 {
                return Err(D::Error::custom("JSON nesting limit exceeded"));
            }
            deserializer.deserialize_any(self)
        }
    }

    impl<'de> Visitor<'de> for ValueVisitor {
        type Value = Value;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON value")
        }

        fn visit_unit<E: Error>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }

        fn visit_bool<E: Error>(self, value: bool) -> Result<Value, E> {
            Ok(Value::Bool(value))
        }

        fn visit_str<E: Error>(self, value: &str) -> Result<Value, E> {
            Ok(Value::String(value.to_owned()))
        }

        fn visit_string<E: Error>(self, value: String) -> Result<Value, E> {
            Ok(Value::String(value))
        }

        fn visit_i64<E: Error>(self, value: i64) -> Result<Value, E> {
            Ok(Value::Number(value.into()))
        }

        fn visit_u64<E: Error>(self, value: u64) -> Result<Value, E> {
            Ok(Value::Number(value.into()))
        }

        fn visit_i128<E: Error>(self, value: i128) -> Result<Value, E> {
            Number::from_i128(value)
                .map(Value::Number)
                .ok_or_else(|| E::custom("JSON integer out of range"))
        }

        fn visit_u128<E: Error>(self, value: u128) -> Result<Value, E> {
            Number::from_u128(value)
                .map(Value::Number)
                .ok_or_else(|| E::custom("JSON integer out of range"))
        }

        fn visit_f64<E: Error>(self, value: f64) -> Result<Value, E> {
            Number::from_f64(value)
                .map(Value::Number)
                .ok_or_else(|| E::custom("non-finite JSON number"))
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
            let mut values = Vec::new();
            while let Some(value) = seq.next_element_seed(ValueVisitor(self.0 + 1))? {
                values.push(value);
            }
            Ok(Value::Array(values))
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let mut values = Map::new();
            while let Some(key) = map.next_key::<LiteralKey>()? {
                match key {
                    LiteralKey::String(key) => {
                        values.insert(key, map.next_value_seed(ValueVisitor(self.0 + 1))?);
                    }
                    LiteralKey::Number if values.is_empty() => {
                        let number = map.next_value::<String>()?;
                        if map.next_key::<LiteralKey>()?.is_some() {
                            return Err(A::Error::custom("invalid JSON number token"));
                        }
                        return number.parse().map(Value::Number).map_err(A::Error::custom);
                    }
                    LiteralKey::Number => {
                        return Err(A::Error::custom("invalid JSON number token"))
                    }
                }
            }
            Ok(Value::Object(values))
        }
    }

    enum LiteralKey {
        String(String),
        Number,
    }

    impl<'de> Deserialize<'de> for LiteralKey {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct KeyVisitor;

            impl<'de> Visitor<'de> for KeyVisitor {
                type Value = LiteralKey;

                fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                    formatter.write_str("a JSON member name")
                }

                fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<LiteralKey, A::Error> {
                    let (key, variant) = data.variant()?;
                    variant.unit_variant()?;
                    Ok(LiteralKey::String(key))
                }

                fn visit_borrowed_str<E: Error>(self, key: &'de str) -> Result<LiteralKey, E> {
                    if key == "$serde_json::private::Number" {
                        Ok(LiteralKey::Number)
                    } else {
                        Err(E::custom("invalid JSON number token"))
                    }
                }
            }

            // Text, Value and Serde string map keys expose enum access when
            // requested. serde_json's synthetic arbitrary-precision number
            // key forwards to visit_borrowed_str. A literal key with that
            // spelling still goes through visit_enum and stays a string.
            deserializer.deserialize_enum("JsonMemberName", &[], KeyVisitor)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LiteralValue;
    use serde_json::{json, Map, Value};

    // The whole decoder is tested where the other copy lives. These cases run
    // here without the wire crate, so without its `raw_value` feature.
    #[test]
    fn json_feature_core_decoder_keeps_marker_keys_and_limits_nesting() {
        for key in [
            "$serde_json::private::Number",
            "$serde_json::private::RawValue",
        ] {
            for text in ["123", "ordinary text"] {
                let expected = Value::Object(Map::from_iter([(key.to_string(), json!(text))]));
                let bytes = serde_json::to_vec(&expected).unwrap();
                let decoded: LiteralValue = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(decoded.0, expected);
                assert_eq!(serde_json::to_vec(&decoded).unwrap(), bytes);
            }
        }
        let nested = |depth| format!("{}null{}", "[".repeat(depth), "]".repeat(depth));
        assert!(serde_json::from_str::<LiteralValue>(&nested(127)).is_ok());
        assert!(serde_json::from_value::<LiteralValue>(
            (0..128).fold(Value::Null, |value, _| json!([value]))
        )
        .is_err());
    }
}
