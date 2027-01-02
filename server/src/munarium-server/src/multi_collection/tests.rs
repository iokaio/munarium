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
    let docs = BTreeMap::from([(
        "a/c".to_string(),
        Document {
            id: "a/c".into(),
            collection: "a",
            chunk_id: "c",
            version: "v",
            text: &quote,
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

/// The frozen cases again, as a single question sees them: the passages have
/// positions instead of names. Every outcome stays, except that a name from
/// outside is one unverified side, because there is no list of visible names.
#[test]
fn frozen_answers_of_a_single_question() {
    let input: Value = serde_json::from_str(include_str!(
        "../../../../../docs/benchmark/multi-collection/input.json"
    ))
    .unwrap();
    let expected: Value = serde_json::from_str(include_str!(
        "../../../../../docs/benchmark/multi-collection/expected.json"
    ))
    .unwrap();
    let served = input["served"].as_array().unwrap();
    let mut ids = BTreeMap::new();
    let mut passages = vec![];
    for hit in input["hits"].as_array().unwrap() {
        let field = |name: &str| hit[name].as_str().unwrap();
        let old = format!("{}/{}", field("collection"), field("chunk_id"));
        if served.contains(&json!(old)) {
            let id = format!("p{}", passages.len() + 1);
            ids.insert(old, id.clone());
            passages.push(Document {
                id,
                collection: field("collection"),
                chunk_id: field("chunk_id"),
                version: field("index_version"),
                text: field("text"),
            });
        }
    }
    let rename = |text: &str| {
        ids.iter()
            .fold(text.to_owned(), |t, (old, new)| t.replace(old, new))
    };
    let answer = rename(input["answer"].as_str().unwrap());
    for proposal in input["proposals"].as_array().unwrap() {
        let case = proposal["case"].as_str().unwrap();
        let mut pair = proposal.clone();
        for key in ["left", "right"] {
            pair[key]["citation_id"] = json!(rename(pair[key]["citation_id"].as_str().unwrap()));
        }
        let mut reply =
            json!({"status":"review","answer":answer,"citations":[],"conflicts":[pair]})
                .to_string();
        let pairs = take_conflicts(&mut reply).unwrap();
        assert!(!reply.contains("conflicts"));
        let report = stateless(passages.clone(), &answer, &pairs, vec![]);
        let value = serde_json::to_value(&report).unwrap();
        for key in ["compared", "not_searched", "partial", "exhaustive"] {
            assert_eq!(value[key], expected[key], "{case}: {key}");
        }
        let collections: Vec<Vec<_>> = report
            .statements
            .iter()
            .map(|s| s.citations.iter().map(|c| &c.collection).collect())
            .collect();
        assert_eq!(json!(collections), expected["statement_collections"]);
        let outcome = match case {
            "unknown" => "unverified",
            _ => expected["outcomes"][case].as_str().unwrap(),
        };
        let found = (report.unverified, report.conflicts.len());
        let wanted = match outcome {
            "conflict" => (0, 1),
            "unverified" => (1, 0),
            _ => (0, 0),
        };
        assert_eq!(found, wanted, "{case}");
    }
    let gap = stateless(vec![], "Nothing was found.", &[], vec!["vacant".into()]);
    assert!(gap.partial && !gap.exhaustive && gap.compared.is_empty());
}

#[test]
fn a_structured_reply_needs_its_list_of_conflicts() {
    for reply in [
        r#"{"status":"supported","answer":"A.","citations":[]}"#,
        r#"{"status":"supported","answer":"A.","citations":[],"conflicts":null}"#,
    ] {
        assert!(take_conflicts(&mut reply.to_string()).is_err(), "{reply}");
    }
    let mut long = "a".repeat(Limit::ComparisonBytes.max() as usize + 1);
    assert!(take_conflicts(&mut long).is_err());
}
