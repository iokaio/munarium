// SPDX-License-Identifier: Apache-2.0
use super::*;
use serde_json::json;

#[test]
fn frozen_multi_collection_answers() {
    let input: Value = serde_json::from_str(include_str!(
        "../../../../../docs/benchmark/multi-collection/input.json"
    ))
    .unwrap();
    let expected: Value = serde_json::from_str(include_str!(
        "../../../../../docs/benchmark/multi-collection/expected.json"
    ))
    .unwrap();
    let mut hits = vec![];
    let mut envelopes = vec![];
    let mut context = String::new();
    for entry in input["hits"].as_array().unwrap() {
        let collection = entry["collection"].as_str().unwrap();
        let chunk = entry["chunk_id"].as_str().unwrap();
        let id = format!("{collection}/{chunk}");
        let version = entry["index_version"].as_str().unwrap();
        let text = entry["text"].as_str().unwrap();
        let path = format!("{collection}.txt");
        hits.push(dto::TurnHitDto {
            collection: collection.into(),
            chunk_id: chunk.into(),
            source_id: collection.into(),
            source_path: path.clone(),
            source_content_hash: "fixture".into(),
            text: text.into(),
            score: 1.,
        });
        envelopes.push(dto::CollectionEnvelopeDto {
            filter: None,
            documents_without_metadata_left_out: None,
            collection: collection.into(),
            envelope: dto::ProvenanceEnvelopeDto {
                chunk_ids: vec![chunk.into()],
                source_ids: vec![collection.into()],
                source_paths: vec![path],
                source_content_hashes: vec!["fixture".into()],
                index_version: version.into(),
                event_watermark: 0,
                provider_fingerprint: None,
            },
        });
        if input["served"].as_array().unwrap().contains(&json!(id)) {
            let doc = munarium_core::model_evidence::envelope(
                "document_hit",
                json!({"collection":collection,"index_version":version}),
                Some(&id),
                json!({"text":text}),
            );
            context.push_str(&format!("{doc}\n"));
        }
    }
    let searched: Vec<String> = serde_json::from_value(input["searched"].clone()).unwrap();
    let visible = searched.iter().map(|c| (c.clone(), c.clone())).collect();
    let evidence = Evidence {
        context: &context,
        hits: &hits,
        envelopes: &envelopes,
        visible: &visible,
        searched: &searched,
        partial: false,
    };
    let cases = input["proposals"].as_array().unwrap();
    assert_eq!(cases.len(), expected["outcomes"].as_object().unwrap().len());
    for proposal in cases {
        let case = proposal["case"].as_str().unwrap();
        let mut text = json!({"answer":input["answer"],"conflicts":[proposal]}).to_string();
        let pairs = extract(&mut text).unwrap();
        assert_eq!(text, input["answer"]);
        let report = evidence.report(&text, &pairs);
        let value = serde_json::to_value(&report).unwrap();
        for key in ["compared", "not_searched", "partial", "exhaustive"] {
            assert_eq!(value[key], expected[key], "{case}: {key}");
        }
        let collections = report
            .statements
            .iter()
            .map(|s| {
                assert_eq!(s.uncited, s.citations.is_empty());
                let span = &text[s.start as usize..s.end as usize];
                s.citations
                    .iter()
                    .map(|c| {
                        assert!(span.contains(&format!("[{}/{}]", c.collection, c.chunk_id)));
                        &c.collection
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(json!(collections), expected["statement_collections"]);
        let outcome = expected["outcomes"][case].as_str().unwrap();
        assert_eq!(
            report.unverified,
            u32::from(outcome == "unverified"),
            "{case}"
        );
        assert_eq!(
            report.conflicts.len(),
            usize::from(outcome == "conflict"),
            "{case}"
        );
        if let Some(c) = report.conflicts.first() {
            assert_eq!(c.left.quote, proposal["left"]["quote"]);
            assert_eq!(c.right.quote, proposal["right"]["quote"]);
            assert_eq!(
                (&*c.left.collection, &*c.left.index_version),
                ("north", "n2")
            );
            assert_eq!(
                (&*c.right.collection, &*c.right.index_version),
                ("south", "s1")
            );
        }
    }
    let old = &input["outside_pin"];
    assert_eq!(
        old["text"],
        cases.iter().find(|v| v["case"] == "old version").unwrap()["left"]["quote"]
    );
    let stale = Evidence {
        context: &context.replace("\"n2\"", "\"n1\""),
        ..evidence
    };
    assert!(
        stale
            .report("North [north/rule#0].", &cases[..1])
            .statements[0]
            .uncited
    );
    let mut malformed = cases[0].clone();
    malformed["right"] = json!({});
    assert_eq!(evidence.report("Test.", &[malformed]).unverified, 1);
    let both = evidence.report("Claim [north/rule#0][north/rule#0][unknown/x].", &[]);
    assert_eq!(both.statements[0].citations.len(), 1);
    let cap = Limit::ComparisonPairs.max() as usize;
    let proposed = vec![cases[0].clone(); cap + 1];
    assert_eq!(evidence.report("Test.", &proposed).conflicts.len(), cap);
}

#[test]
fn multi_collection_limits_and_plain_answer() {
    let mut plain = "No citation.".to_string();
    assert!(extract(&mut plain).unwrap().is_empty());
    assert_eq!(plain, "No citation.");
    assert!(extract(&mut "a".repeat(Limit::ComparisonBytes.max() as usize + 1)).is_err());
    let quote = "x".repeat(Limit::ComparisonQuote.max() as usize + 1);
    let hit = dto::TurnHitDto {
        collection: "a".into(),
        chunk_id: "c".into(),
        source_id: "s".into(),
        source_path: "path".into(),
        source_content_hash: "hash".into(),
        text: quote.clone(),
        score: 1.,
    };
    let docs = BTreeMap::from([(
        "a/c".to_string(),
        Document {
            hit: &hit,
            version: "v",
        },
    )]);
    assert!(side(&json!({"citation_id":"a/c","quote":quote}), &docs).is_none());
    assert!(side(&json!({"citation_id":"a/c","quote":&quote[1..]}), &docs).is_some());
}

#[test]
fn comparison_reply_byte_boundary() {
    let answer = "é".repeat(131_058);
    let mut text = format!(r#"{{"answer":"{answer}","conflicts":[]}}"#);
    assert_eq!(text.len(), 262_144);
    let mut kept = text.clone();
    assert!(extract(&mut kept).unwrap().is_empty());
    assert_eq!(kept, answer);
    text.push(' ');
    let KernelError::Provider(detail) = extract(&mut text).unwrap_err() else {
        panic!("expected provider error");
    };
    assert_eq!(
        detail,
        "session.comparison_bytes limit 262144 bytes, received 262145 (fixed in Server)"
    );
}
