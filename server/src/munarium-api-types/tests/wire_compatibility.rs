// SPDX-License-Identifier: Apache-2.0
//! Published numeric JSON shapes and the existing direction-specific policy.
use munarium_api_types as dto;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};

fn round_trip<T: DeserializeOwned + Serialize>(value: Value) -> Value {
    let bytes = serde_json::to_vec(&value).unwrap();
    let parsed: T = serde_json::from_slice(&bytes).unwrap();
    serde_json::to_value(parsed).unwrap()
}

#[test]
fn evidence_rows_schema_requires_a_nonnegative_integer_total() {
    use utoipa::PartialSchema;

    let schema = serde_json::to_value(dto::EvidenceRowsResponse::schema()).unwrap();
    assert!(schema["required"]
        .as_array()
        .unwrap()
        .contains(&json!("total")));
    let total = &schema["properties"]["total"];
    assert_eq!(total["type"], "integer");
    assert_eq!(total["minimum"], 0);
    let description = total["description"].as_str().unwrap();
    assert!(description.contains("required"));
    assert!(!description.contains("None"));
    assert!(!description.contains("omit"));
}

#[test]
fn evidence_rows_rust_reader_preserves_optional_total() {
    let omitted = json!({"evidence_id": "ev-1", "from": 0, "rows": [{}], "has_more": true});
    let mut page = omitted.clone();
    page["total"] = Value::Null;
    for input in [omitted.clone(), page.clone()] {
        let decoded: dto::EvidenceRowsResponse = serde_json::from_value(input).unwrap();
        assert_eq!(decoded.total, None);
        assert_eq!(serde_json::to_value(decoded).unwrap(), omitted);
    }
    page["total"] = json!(3);
    let decoded: dto::EvidenceRowsResponse = serde_json::from_value(page.clone()).unwrap();
    assert_eq!(decoded.total, Some(3_usize));
    assert_eq!(serde_json::to_value(decoded).unwrap(), page);
}

#[test]
fn wire_integer_json_fields_remain_exact_numeric_tokens() {
    for value in [
        0,
        (1u64 << 53) - 1,
        1u64 << 53,
        (1u64 << 53) + 1,
        i64::MAX as u64,
        u64::MAX,
    ] {
        let head = round_trip::<dto::HeadResponse>(json!({"head_seq": value}));
        assert_eq!(head["head_seq"].as_u64(), Some(value));
        assert!(serde_json::to_string(&head)
            .unwrap()
            .contains(&format!(":{value}")));
        let counter =
            round_trip::<dto::CounterDto>(json!({"key":"fixture", "total":value, "budget":value}));
        assert_eq!(counter["total"].as_u64(), Some(value));
        assert_eq!(counter["budget"].as_u64(), Some(value));
        let context = round_trip::<dto::ComposedContextDto>(
            json!({"sections":[], "text":"", "estimated_tokens":value, "content_hash":"opaque-hash", "as_of_seq":value}),
        );
        assert_eq!(context["estimated_tokens"].as_u64(), Some(value));
        assert_eq!(context["as_of_seq"].as_u64(), Some(value));
        let completion = round_trip::<dto::TurnCompletionDto>(
            json!({"provider":"fixture", "model":"opaque:model", "was_override":false, "text":"", "input_tokens":value, "output_tokens":value}),
        );
        assert_eq!(completion["input_tokens"].as_u64(), Some(value));
        assert_eq!(completion["output_tokens"].as_u64(), Some(value));
        let envelope = round_trip::<dto::ProvenanceEnvelopeDto>(
            json!({"chunk_ids":[], "source_ids":[], "source_paths":[], "source_content_hashes":[], "index_version":"opaque:version", "event_watermark":value}),
        );
        assert_eq!(envelope["event_watermark"].as_u64(), Some(value));
    }
    // Signed DTOs preserve their entire transport range. The report operation
    // separately validates that actual usage is representable and nonnegative.
    for value in [
        i64::MIN,
        -1,
        0,
        (1i64 << 53) - 1,
        1i64 << 53,
        (1i64 << 53) + 1,
        i64::MAX,
    ] {
        let row = round_trip::<dto::BudgetRow>(
            json!({"config":"fixture", "tier":"fast", "day":"2026-01-01", "held_tokens":value, "settled_tokens":value, "reservations":value, "limit":value, "remaining":value}),
        );
        for field in [
            "held_tokens",
            "settled_tokens",
            "reservations",
            "limit",
            "remaining",
        ] {
            assert_eq!(row[field].as_i64(), Some(value));
        }
        for field in ["held_tokens_exact", "settled_tokens_exact"] {
            assert!(
                row.get(field).is_none(),
                "{field} is only for larger totals"
            );
        }
    }
    // A total above the signed range is text, beside the integer at its limit.
    let large = json!({"config":"fixture", "tier":"fast", "day":"2026-01-01", "held_tokens":1, "settled_tokens":i64::MAX, "settled_tokens_exact":"9223372036854775808", "reservations":2, "remaining":0});
    assert_eq!(round_trip::<dto::BudgetRow>(large.clone()), large);
}

#[test]
fn wire_integer_requests_reject_malformed_fractional_negative_and_overflow() {
    for value in [
        "-1",
        "0.5",
        "1.0",
        "18446744073709551616",
        "\"9007199254740993\"",
        "true",
        "[]",
        "NaN",
        "1e999",
    ] {
        let body = format!(r#"{{"key":"fixture","scope_path":"fixture","count":{value}}}"#);
        assert!(
            serde_json::from_str::<dto::RecordCountsRequest>(&body).is_err(),
            "{value}"
        );
    }
    for value in ["-1", "1.5", "4294967296"] {
        let body = format!(r#"{{"max_tokens":{value}}}"#);
        assert!(
            serde_json::from_str::<dto::CompleteRequest>(&body).is_err(),
            "{value}"
        );
    }
    let max: dto::CompleteRequest = serde_json::from_str(r#"{"max_tokens":4294967295}"#).unwrap();
    assert_eq!(max.max_tokens, Some(u32::MAX));
}

#[test]
fn wire_additions_null_and_omission_keep_existing_policy() {
    let previous = json!({"claim_type":"fact","subject":"fixture","key":"key","value":"value"});
    let mut current = previous.clone();
    current["future_control"] = json!({"allowed":true});
    current["expected_head"] = Value::Null;
    current["evidence"] = Value::Null;
    current["provenance"] = Value::Null;
    let old: dto::ProposeClaimRequest = serde_json::from_value(previous).unwrap();
    let new: dto::ProposeClaimRequest = serde_json::from_value(current).unwrap();
    assert_eq!(
        serde_json::to_value(old).unwrap(),
        serde_json::to_value(new).unwrap()
    );
    let response = round_trip::<dto::HeadResponse>(
        json!({"head_seq":9007199254740993u64,"future_field":{"enabled":true}}),
    );
    assert_eq!(response, json!({"head_seq":9007199254740993u64}));
    for unknown in [json!("future"), Value::Null, json!(255)] {
        assert!(serde_json::from_value::<dto::ClaimStatusDto>(unknown.clone()).is_err());
        assert!(serde_json::from_value::<dto::SeverityDto>(unknown.clone()).is_err());
        assert!(serde_json::from_value::<dto::ProvenanceDto>(unknown).is_err());
    }
}

#[test]
fn disclosed_responses_decode_from_values_and_json_text() {
    let extension =
        json!({"version": 1, "engine": "postgresql", "lexical_domain": "fixture", "legs": []});
    let metadata = json!({"$serde_json::private::RawValue": "ordinary text", "id": u64::MAX});
    let search = json!({
        "hits":[{"chunk_id":"chunk", "source_id":"source", "source_path":"fixture.txt",
                 "source_content_hash":"hash", "text":"text","score":1.0,"metadata":metadata}],
        "envelope":{"chunk_ids":[],"source_ids":[],"source_paths":[],"source_content_hashes":[],
                    "index_version":"fixture","event_watermark":u64::MAX},
        "execution":extension
    });
    let bytes = serde_json::to_vec(&search).unwrap();
    let from_text: dto::DisclosedSearchResponse = serde_json::from_reader(&bytes[..]).unwrap();
    let from_value: dto::DisclosedSearchResponse = serde_json::from_value(search).unwrap();
    for dto in [from_text, from_value] {
        assert_eq!(dto.result.hits[0].metadata, Some(metadata.clone()));
        assert_eq!(dto.result.envelope.event_watermark, u64::MAX);
        assert_eq!(dto.execution.unwrap().version, 1);
    }

    let turn = json!({"session_id":"session","ordinal":1,"collections_searched":[],"hits":[],"envelopes":[],
        "coverage":{"policy":"require","complete":true,"members":[],"withheld_claims":[]},
        "execution":{"version":1,"stages":[]}});
    let from_text: dto::CoveredTurnResponse =
        serde_json::from_str(&serde_json::to_string(&turn).unwrap()).unwrap();
    let from_value: dto::CoveredTurnResponse = serde_json::from_value(turn).unwrap();
    for dto in [from_text, from_value] {
        assert_eq!(dto.turn.session_id, "session");
        assert!(dto.coverage.unwrap().complete);
        assert_eq!(dto.execution.unwrap().version, 1);
    }
}

#[test]
fn request_and_status_objects_decode_from_values() {
    let payload = json!({"$serde_json::private::Number": "12", "exact": u64::MAX});
    let search: dto::SearchRequest = serde_json::from_value(json!({"filter": payload})).unwrap();
    assert_eq!(search.filter, Some(payload.clone()));
    let lock: dto::LockAnchorRequest = serde_json::from_value(
        json!({"subject":"fixture", "key":"key", "value":"value", "evidence":payload}),
    )
    .unwrap();
    assert_eq!(lock.evidence, Some(payload.clone()));
    let seal: dto::SealEvidenceRequest =
        serde_json::from_value(json!({"manifest":payload})).unwrap();
    assert_eq!(seal.manifest, payload);
    let draft: dto::UpdateAnswersRequest =
        serde_json::from_value(json!({"answers":payload})).unwrap();
    assert_eq!(draft.answers, payload);
    let index: dto::IndexStatusResponse = serde_json::from_value(
        json!({"index_version":"idx","shape_ref":"fixture","event_watermark":0,"active":true,"manifest":payload}),
    )
    .unwrap();
    assert_eq!(index.manifest, payload);
    let run: dto::RunbookStepDto = serde_json::from_value(
        json!({"ordinal":1,"name":"fixture","state":"done","detail":payload}),
    )
    .unwrap();
    assert_eq!(run.detail, Some(payload));
}

#[cfg(feature = "proto")]
#[test]
fn native_protobuf_json_fields_and_dtos_preserve_literal_members() {
    use munarium_proto::mmp::v1 as pb;

    let evidence = json!({"$serde_json::private::Number": "123", "exact": u64::MAX});
    let request: dto::ProposeClaimRequest = pb::ProposeClaimRequest {
        evidence_json: serde_json::to_string(&evidence).unwrap(),
        ..Default::default()
    }
    .into();
    let from_value: dto::ProposeClaimRequest =
        serde_json::from_value(serde_json::to_value(request).unwrap()).unwrap();
    assert_eq!(from_value.evidence, Some(evidence));
}

#[cfg(feature = "proto")]
#[test]
fn wire_typed_protobuf_integer_and_unknown_enum_policy() {
    use munarium_proto::mmp::v1 as pb;
    for value in [
        (1u64 << 53) - 1,
        1u64 << 53,
        (1u64 << 53) + 1,
        i64::MAX as u64,
        u64::MAX,
    ] {
        let claim: dto::ClaimDto = pb::Claim {
            seq: value,
            claim_type: 999,
            status: 999,
            provenance: 999,
            ..Default::default()
        }
        .into();
        assert_eq!(claim.seq, value);
        assert_eq!(claim.claim_type, dto::ClaimTypeDto::Fact);
        assert_eq!(claim.status, dto::ClaimStatusDto::Disputed);
        assert_eq!(claim.provenance, dto::ProvenanceDto::Emergent);
        let back: pb::Claim = claim.into();
        assert_eq!(back.seq, value);
        let finding: dto::GateFindingDto = pb::GateFinding {
            severity: 999,
            ..Default::default()
        }
        .into();
        assert_eq!(finding.severity, dto::SeverityDto::Block);
        let request: dto::ProposeClaimRequest = pb::ProposeClaimRequest {
            expected_head: Some(value),
            ..Default::default()
        }
        .into();
        assert_eq!(request.expected_head, Some(value));
    }
}

#[test]
fn statement_support_is_optional_and_preserved() {
    let mut legacy = json!({"provider":"p","model":"m","was_override":false,"text":"Yes.","input_tokens":3,"output_tokens":2});
    assert_eq!(round_trip::<dto::TurnCompletionDto>(legacy.clone()), legacy);
    legacy["statement_support"] = json!({"mode":"disclose","refused":false,
        "supported":0,"weak":0,"unsupported":1,"not_checked":0,"not_statement":0,
        "results":[{"start":0,"end":4,"result":"unsupported","reason":"uncited","passages":0}]});
    assert_eq!(round_trip::<dto::TurnCompletionDto>(legacy.clone()), legacy);
}
