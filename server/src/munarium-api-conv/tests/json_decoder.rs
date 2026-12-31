// SPDX-License-Identifier: Apache-2.0
//! `munarium-core` and `munarium-api-types` each hold the JSON decoder, because
//! neither crate may depend on the other. This crate depends on both, so it
//! fails when one copy changes alone. The wire crate's `optional` and `value`
//! helpers have no copy in core and are tested in that crate.

fn decoder<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let (_, rest) = source.split_once(start).expect("start of the decoder");
    let (decoder, _) = rest.split_once(end).expect("end of the decoder");
    decoder.trim_end()
}

#[test]
fn both_json_decoders_have_the_same_source() {
    let core = include_str!("../../munarium-core/src/json.rs").replace("\r\n", "\n");
    let wire = include_str!("../../munarium-api-types/src/lib.rs").replace("\r\n", "\n");
    let core = decoder(&core, "\nmod decoder {\n", "\n}\n");
    let wire = decoder(&wire, "\npub mod json {\n", "\n    pub fn optional<");
    assert!(core.contains("pub struct LiteralValue(pub Value);"));
    assert!(core.contains("impl<'de> Deserialize<'de> for LiteralKey"));
    assert_eq!(core, wire, "change both JSON decoders together");
}

#[test]
fn core_exports_the_compared_decoder() {
    assert_eq!(
        std::any::type_name::<munarium_core::json::LiteralValue>(),
        "munarium_core::json::decoder::LiteralValue"
    );
}
