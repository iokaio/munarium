// SPDX-License-Identifier: Apache-2.0
//! Catalog compatibility and field combinations, without dispatching a call.
use super::*;

#[test]
fn every_offered_input_schema_has_an_object_root_without_combinators() {
    let mut incompatible = Vec::new();
    for spec in CATALOG {
        for offer in [Offer::Full, Offer::RecoveryOnly] {
            if !spec.keyed && offer == Offer::RecoveryOnly {
                continue;
            }
            let s = input_schema(spec, offer);
            assert_eq!(s["type"], "object", "{} {offer:?}", spec.name);
            assert!(s["properties"].is_object(), "{} {offer:?}", spec.name);
            for word in ["oneOf", "anyOf", "allOf", "not", "if", "enum", "const"] {
                if s.get(word).is_some() {
                    incompatible.push((spec.name, offer, word));
                }
            }
        }
    }
    assert!(incompatible.is_empty(), "{incompatible:?}");
}

fn combinations(values: Value, mut check: impl FnMut(&Args)) {
    let fields = values.as_object().unwrap();
    for bits in 0..(1usize << fields.len()) {
        let args = fields
            .iter()
            .enumerate()
            .filter(|(i, _)| bits & (1 << i) != 0)
            .map(|(_, (key, value))| (key.clone(), value.clone()))
            .collect();
        check(&args);
    }
}

#[test]
fn ask_field_combinations_are_enforced_before_dispatch() {
    let spec = find("ask").unwrap();
    let mut accepted = 0;
    let mut legacy = (0, 0);
    combinations(
        json!({
            "operation_key":{"id":"one-operation-key","expires_at":"2030-01-01T00:00:00Z"},
            "collections":["a"],"question":"q","effective_on":"2026-01-01",
            "runbook":"r","query":"q","session_id":"s","top_k":1,
            "complete":true,"research_profile":"p","filter":{"media_types":["text/plain"]},
            "multi_collection":true
        }),
        |args| {
            let recover = args.len() == 1;
            let matches = |required: [&str; 2], optional: &[&str]| {
                required.iter().all(|k| args.contains_key(*k))
                    && args.keys().all(|k| {
                        k == "operation_key"
                            || required.contains(&k.as_str())
                            || optional.contains(&k.as_str())
                    })
            };
            let collections = matches(
                ["collections", "question"],
                &["effective_on", "filter", "multi_collection"],
            );
            let runbook = matches(
                ["runbook", "query"],
                &[
                    "filter",
                    "session_id",
                    "top_k",
                    "complete",
                    "research_profile",
                ],
            );
            let allowed = args.contains_key("operation_key") && (recover || collections || runbook);
            let checked = classify(spec, args).and_then(|form| match form {
                Form::Recover(_) => Ok(true),
                Form::Execute(_) => plan(spec, args).map(|_| false),
                Form::Read => panic!("ask requires a key"),
            });
            // The 1.6 listing had the same forms without the later fields. Check every
            // subset of its ten fields, including key-only receipt recovery.
            if !args.contains_key("filter") && !args.contains_key("multi_collection") {
                legacy.0 += 1;
                legacy.1 += usize::from(checked.is_ok());
            }
            if allowed {
                assert_eq!(checked.unwrap(), recover);
                accepted += 1;
            } else {
                let e = checked.unwrap_err();
                assert_eq!(e.slug, "invalid-input");
                assert!(!e.detail.is_empty());
                if args.contains_key("operation_key")
                    && args.contains_key("collections") == args.contains_key("runbook")
                {
                    assert!(e.detail.contains("operation_key alone"));
                }
            }
        },
    );
    assert_eq!(legacy, (1024, 1 + 2 + 16));
    assert_eq!(accepted, 1 + 8 + 32);
}

#[test]
fn ask_passes_the_comparison_to_the_question_only() {
    let spec = find("ask").unwrap();
    let args = |v: Value| v.as_object().unwrap().clone();
    let base = json!({"collections":["a","b"],"question":"q"});
    let body = |v: &Value| plan(spec, &args(v.clone())).map(|p| p.body.unwrap());
    assert!(body(&base).unwrap().get("multi_collection").is_none());
    for on in [false, true] {
        let mut wanted = base.clone();
        wanted["multi_collection"] = json!(on);
        assert_eq!(body(&wanted).unwrap()["multi_collection"], on);
    }
    let mut wrong = base;
    wrong["multi_collection"] = json!("yes");
    assert!(body(&wrong).is_err());
    let turn = json!({"runbook":"r","query":"q","multi_collection":true});
    assert!(body(&turn).is_err(), "the runbook version decides");
}

#[test]
fn usage_report_field_combinations_are_enforced_before_dispatch() {
    let spec = find("usage_report").unwrap();
    let mut accepted = 0;
    for report in ["usage", "cost", "budgets"] {
        combinations(
            json!({"report":report,"limit":1,"cursor":"page",
            "group_by":"uid","from":"2026-01-01T00:00:00Z","to":"2026-01-02T00:00:00Z"}),
            |args| {
                let allowed = args.contains_key("report")
                    && (report == "usage" || !args.contains_key("group_by"))
                    && (report != "budgets"
                        || (!args.contains_key("from") && !args.contains_key("to")));
                assert!(matches!(classify(spec, args), Ok(Form::Read)));
                let checked = plan(spec, args);
                if allowed {
                    checked.unwrap();
                    accepted += 1;
                } else {
                    let e = checked.unwrap_err();
                    assert_eq!(e.slug, "invalid-input");
                    assert!(!e.detail.is_empty());
                    if args.contains_key("report") {
                        assert!(e.detail.contains("usage_report"));
                        assert!(e.detail.contains(report));
                    }
                }
            },
        );
    }
    assert_eq!(accepted, 32 + 16 + 4);
}

#[test]
fn fields_describe_the_supported_argument_forms() {
    let ask = find("ask").unwrap();
    let full = input_schema(ask, Offer::Full);
    let key = input_schema(ask, Offer::RecoveryOnly);
    assert_eq!(full["required"], json!(["operation_key"]));
    assert_eq!(key["properties"].as_object().unwrap().len(), 1);
    assert!(key["properties"]["operation_key"]["description"]
        .as_str()
        .unwrap()
        .contains("alone"));
    for (field, required) in [
        ("collections", "question"),
        ("question", "collections"),
        ("effective_on", "collections"),
        ("multi_collection", "collections"),
        ("runbook", "query"),
        ("query", "runbook"),
        ("top_k", "runbook"),
        ("session_id", "runbook"),
        ("research_profile", "runbook"),
        ("complete", "runbook"),
    ] {
        assert!(full["properties"][field]["description"]
            .as_str()
            .unwrap()
            .contains(required));
    }
    let usage = input_schema(find("usage_report").unwrap(), Offer::Full);
    assert_eq!(usage["required"], json!(["report"]));
    for field in ["group_by", "from", "to", "report"] {
        let d = usage["properties"][field]["description"].as_str().unwrap();
        assert!(d.contains("usage") && d.contains("cost") && d.contains("budgets"));
    }
}
