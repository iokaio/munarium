// SPDX-License-Identifier: Apache-2.0
//! The fixed notes on a reply: which condition each one reports, and whether it
//! makes the cost unknown.

use munarium_providers::accounting;
use serde_json::{json, Value};

fn labels(provider: &str, body: &Value) -> Vec<&'static str> {
    accounting::reply_notes(provider, body, false)
        .into_iter()
        .map(|note| note.label())
        .collect()
}

fn anthropic_body() -> Value {
    json!({"type": "message", "stop_reason": "end_turn", "stop_details": null, "usage": {
        "input_tokens": 26, "output_tokens": 3,
        "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0,
        "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0},
        "output_tokens_details": {"thinking_tokens": 0},
        "server_tool_use": {"web_search_requests": 0, "web_fetch_requests": 0},
        "service_tier": "standard", "inference_geo": "global", "speed": "standard"
    }})
}

fn openai_body() -> Value {
    json!({"service_tier": "default",
    "choices": [{"finish_reason": "stop", "message": {"content": "42", "refusal": null}}],
    "usage": {
        "prompt_tokens": 24, "completion_tokens": 9, "total_tokens": 33,
        "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0, "audio_tokens": 0},
        "completion_tokens_details": {"reasoning_tokens": 6, "audio_tokens": 0}
    }})
}

/// Set (or, with None, remove) one field and return the notes, whether the
/// Server treats the cost as unknown, and whether counts stay reliable.
fn with(provider: &str, pointer: &str, value: Option<Value>) -> (Vec<&'static str>, bool, bool) {
    let mut body = if provider == "anthropic" {
        anthropic_body()
    } else {
        openai_body()
    };
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    let parent = body.pointer_mut(parent).unwrap().as_object_mut().unwrap();
    match value {
        Some(value) => parent.insert(key.into(), value),
        None => parent.remove(key),
    };
    let usage = accounting::usage(provider, &body, false);
    let notes = accounting::reply_notes(provider, &body, false);
    let reliable = accounting::counts_reliable(&usage, &notes);
    let labels = notes.into_iter().map(|note| note.label()).collect();
    (labels, usage.unknown_categories, reliable)
}

#[test]
fn complete_standard_replies_have_no_notes() {
    for (provider, body) in [("anthropic", anthropic_body()), ("openai", openai_body())] {
        let usage = accounting::usage(provider, &body, false);
        let notes = accounting::reply_notes(provider, &body, false);
        assert_eq!(labels(provider, &body), Vec::<&str>::new(), "{provider}");
        assert!(!usage.unknown_categories);
        assert!(accounting::counts_reliable(&usage, &notes));
    }
}

/// Provider, field, new value, label, whether the cost becomes unknown and whether
/// the counts stay reliable.
type Row<'a> = (&'a str, &'a str, Option<Value>, &'a str, bool, bool);

/// Each row changes one field of a standard reply. The label comes from a fixed
/// list, and the last two columns say whether cost becomes unknown and whether
/// counts remain reliable for token budgets.
#[test]
fn each_billing_change_is_noted_with_its_fixed_label() {
    let tools = |search: Value, fetch: Value| {
        Some(json!({"web_search_requests": search, "web_fetch_requests": fetch}))
    };
    let tier = "service_tier_not_standard";
    let tier_bad = "service_tier_malformed";
    let stated = "service_tier_not_stated";
    let mut rows: Vec<Row> = vec![
        // A missing tier leaves the Server's result as it was and is only noted.
        ("openai", "/service_tier", None, stated, false, true),
        (
            "openai",
            "/service_tier",
            Some(Value::Null),
            stated,
            false,
            true,
        ),
        (
            "anthropic",
            "/usage/service_tier",
            None,
            stated,
            false,
            true,
        ),
        (
            "anthropic",
            "/usage/inference_geo",
            None,
            "geography_not_stated",
            false,
            true,
        ),
        (
            "anthropic",
            "/usage/inference_geo",
            Some(json!("us")),
            "geography_not_standard",
            true,
            true,
        ),
        (
            "anthropic",
            "/usage/inference_geo",
            Some(Value::Null),
            "geography_malformed",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/inference_geo",
            Some(json!("")),
            "geography_malformed",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/inference_geo",
            Some(json!(1)),
            "geography_malformed",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/server_tool_use",
            tools(json!(1), json!(0)),
            "server_tool_use",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/server_tool_use",
            tools(json!(0), json!(1)),
            "server_tool_use",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/server_tool_use",
            tools(json!("0"), json!(0)),
            "server_tool_use",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/server_tool_use",
            tools(json!(-1), json!(0)),
            "server_tool_use",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/server_tool_use",
            Some(json!({})),
            "server_tool_use",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/server_tool_use",
            Some(json!({"web_search_requests": 0})),
            "server_tool_use",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/server_tool_use",
            Some(Value::Null),
            "server_tool_use",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/server_tool_use/other_requests",
            Some(json!(0)),
            "server_tool_use",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/cache_creation/ephemeral_1h_input_tokens",
            Some(json!(5)),
            "cache_creation_detail",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/cache_creation",
            Some(Value::Null),
            "cache_creation_detail",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/output_tokens_details",
            Some(Value::Null),
            "output_detail",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/new_field",
            Some(json!(0)),
            "unlisted_usage_field",
            true,
            false,
        ),
        (
            "openai",
            "/usage/new_field",
            Some(json!(0)),
            "unlisted_usage_field",
            true,
            false,
        ),
        (
            "openai",
            "/usage/speed",
            Some(json!("standard")),
            "unlisted_usage_field",
            true,
            false,
        ),
        (
            "openai",
            "/usage/service_tier",
            Some(json!("default")),
            "unlisted_usage_field",
            true,
            false,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details/cache_write_tokens",
            Some(json!(5)),
            "cache_write",
            true,
            true,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details/cache_write_tokens",
            Some(json!("0")),
            "input_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details/cache_write_tokens",
            Some(Value::Null),
            "input_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details/image_tokens",
            Some(json!(1)),
            "input_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details/cached_tokens",
            Some(json!("0")),
            "input_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details/cached_tokens",
            Some(Value::Null),
            "input_detail_null",
            true,
            true,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details",
            Some(Value::Null),
            "input_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/completion_tokens_details/audio_tokens",
            Some(json!(1)),
            "output_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/completion_tokens_details/reasoning_tokens",
            Some(Value::Null),
            "output_detail_null",
            true,
            true,
        ),
        (
            "openai",
            "/usage/completion_tokens_details",
            Some(Value::Null),
            "output_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/total_tokens",
            Some(Value::Null),
            "total_tokens_null",
            true,
            true,
        ),
        ("openai", "/usage", None, "usage_missing", false, false),
        ("anthropic", "/usage", None, "usage_missing", false, false),
    ];
    for value in [
        "priority",
        "flex",
        "scale",
        "auto",
        "fast",
        "ultrafast",
        "standard",
        "Default",
        "custom-tier",
    ] {
        rows.push((
            "openai",
            "/service_tier",
            Some(json!(value)),
            tier,
            true,
            true,
        ));
    }
    for value in [json!(""), json!(1), json!(true), json!([]), json!({})] {
        rows.push((
            "openai",
            "/service_tier",
            Some(value),
            tier_bad,
            true,
            false,
        ));
    }
    for value in ["priority", "batch", "default"] {
        rows.push((
            "anthropic",
            "/usage/service_tier",
            Some(json!(value)),
            tier,
            true,
            true,
        ));
    }
    for value in [json!(""), json!(1), Value::Null] {
        rows.push((
            "anthropic",
            "/usage/service_tier",
            Some(value),
            tier_bad,
            true,
            false,
        ));
    }
    for value in ["fast", "Standard"] {
        rows.push((
            "anthropic",
            "/usage/speed",
            Some(json!(value)),
            "speed_not_standard",
            true,
            true,
        ));
    }
    for value in [json!(""), json!(1), Value::Null] {
        rows.push((
            "anthropic",
            "/usage/speed",
            Some(value),
            "speed_malformed",
            true,
            false,
        ));
    }
    for value in [json!(999), json!(0), json!("33"), json!(-1), json!(33.5)] {
        rows.push((
            "openai",
            "/usage/total_tokens",
            Some(value),
            "total_tokens",
            true,
            false,
        ));
    }
    let mut wrong = Vec::new();
    for (provider, pointer, value, label, unknown, reliable) in rows {
        let got = with(provider, pointer, value.clone());
        // A missing usage object also leaves the fields inside it not stated.
        let labelled = if label == "usage_missing" {
            got.0.contains(&label)
        } else {
            got.0 == [label]
        };
        if !labelled || got.1 != unknown || got.2 != reliable {
            wrong.push(format!(
                "{provider} {pointer} {value:?}: {got:?}, expected {label} unknown={unknown} reliable={reliable}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn one_hour_cache_write_and_conservative_counts_reliable_boundaries() {
    // Consistent Anthropic 1-hour cache creation keeps counts reliable while price stays unknown.
    let mut body = anthropic_body();
    body["usage"]["cache_creation_input_tokens"] = json!(15);
    body["usage"]["cache_creation"] =
        json!({"ephemeral_5m_input_tokens": 5, "ephemeral_1h_input_tokens": 10});
    let usage = accounting::usage("anthropic", &body, false);
    let notes = accounting::reply_notes("anthropic", &body, false);
    assert_eq!(usage.input, Some(41));
    assert_eq!(usage.cache_write, Some(15));
    assert!(usage.unknown_categories);
    assert_eq!(labels("anthropic", &body), vec!["one_hour_cache_write"]);
    assert!(accounting::counts_reliable(&usage, &notes));

    // Legacy observers without notes treat unknown_categories as unreliable.
    assert!(!accounting::counts_reliable(&usage, &[]));
    assert!(!accounting::counts_reliable(
        &usage,
        &[accounting::ReplyNote::ServiceTierNotStated]
    ));

    // A price-only note combined with a contradictory total stays unreliable.
    let mut mixed = openai_body();
    mixed["service_tier"] = json!("priority");
    mixed["usage"]["total_tokens"] = json!(999);
    let mixed_usage = accounting::usage("openai", &mixed, false);
    let mixed_notes = accounting::reply_notes("openai", &mixed, false);
    assert!(mixed_usage.unknown_categories);
    assert!(!accounting::counts_reliable(&mixed_usage, &mixed_notes));
}

#[test]
fn openai_cache_writes_are_reported_and_embedding_totals_are_checked() {
    let mut body = openai_body();
    body["usage"]["prompt_tokens_details"]["cache_write_tokens"] = json!(5);
    assert_eq!(
        accounting::usage("openai", &body, false).cache_write,
        Some(5)
    );
    body["usage"]["prompt_tokens_details"]["cache_write_tokens"] = json!("5");
    assert_eq!(accounting::usage("openai", &body, false).cache_write, None);
    for (total, unknown) in [(7, false), (8, true)] {
        let body = json!({"usage": {"prompt_tokens": 7, "total_tokens": total}});
        let usage = accounting::usage("openai", &body, true);
        assert_eq!(
            (usage.unknown_categories, usage.output),
            (unknown, Some(0)),
            "{total}"
        );
        assert_eq!(
            accounting::reply_notes("openai", &body, true).len(),
            usize::from(unknown)
        );
    }
    // A sum that does not fit is not a match.
    let body =
        json!({"usage": {"prompt_tokens": u64::MAX, "completion_tokens": 1, "total_tokens": 0}});
    assert!(accounting::usage("openai", &body, false).unknown_categories);
}

/// An error object or a refusal in a reply with status 200 is noted for both
/// providers. What the adapter returns to its caller is not decided here.
#[test]
fn error_objects_and_refusals_are_noted() {
    let error =
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": "x"}});
    assert!(labels("anthropic", &error).contains(&"error_object"));
    assert!(labels("openai", &json!({"error": {"message": "x"}})).contains(&"error_object"));
    assert!(labels("openai", &json!({"error": "x"})).contains(&"error_object"));
    // Some compatible services send a null error beside a good reply.
    assert_eq!(
        with("openai", "/error", Some(Value::Null)).0,
        Vec::<&str>::new()
    );
    for refusal in [json!("fixture"), json!(""), json!(1)] {
        let (notes, unknown, reliable) =
            with("openai", "/choices/0/message/refusal", Some(refusal));
        assert_eq!((notes, unknown, reliable), (vec!["refusal"], false, true));
    }
    let part = json!([{"type": "refusal", "refusal": "fixture"}]);
    assert_eq!(
        with("openai", "/choices/0/message/content", Some(part)).0,
        ["refusal"]
    );
    assert_eq!(
        with(
            "openai",
            "/choices/0/finish_reason",
            Some(json!("content_filter"))
        )
        .0,
        ["refusal"]
    );
    assert_eq!(
        with("anthropic", "/stop_reason", Some(json!("refusal"))).0,
        ["refusal"]
    );
    let details = json!({"type": "refusal", "category": null});
    assert_eq!(
        with("anthropic", "/stop_details", Some(details)).0,
        ["refusal"]
    );
}

#[test]
fn parts_must_fit_their_totals_and_sums_must_not_overflow() {
    use munarium_core::money::{calculate, PriceSnapshot};

    let sample_price = |provider: &str| -> PriceSnapshot {
        serde_json::from_value(json!({
            "id": "fictional", "provider": provider,
            "route": "a".repeat(64), "model": "fixture", "currency": "USD",
            "valid_from": "2026-01-01T00:00:00Z", "valid_until": "2099-01-01T00:00:00Z",
            "basis": "inclusive",
            "rates": {
                "input": {"micro_units": 100_000, "per_tokens": 1_000_000},
                "output": {"micro_units": 500_000, "per_tokens": 1_000_000}
            }
        }))
        .unwrap()
    };

    // Equality boundaries and Anthropic exclusive input must stay valid.
    let valid_boundaries = [
        (
            "openai cached == prompt and reasoning == completion",
            "openai",
            json!({"service_tier": "default", "usage": {
                "prompt_tokens": 10, "completion_tokens": 9, "total_tokens": 19,
                "prompt_tokens_details": {"cached_tokens": 10, "cache_write_tokens": 0},
                "completion_tokens_details": {"reasoning_tokens": 9}
            }}),
            Vec::<&str>::new(),
            false,
        ),
        (
            "openai cached + cache_write == prompt",
            "openai",
            json!({"service_tier": "default", "usage": {
                "prompt_tokens": 10, "completion_tokens": 9, "total_tokens": 19,
                "prompt_tokens_details": {"cached_tokens": 6, "cache_write_tokens": 4},
                "completion_tokens_details": {"reasoning_tokens": 0}
            }}),
            vec!["cache_write"],
            true,
        ),
        (
            "openai zero totals and zero subsets",
            "openai",
            json!({"service_tier": "default", "usage": {
                "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0,
                "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
                "completion_tokens_details": {"reasoning_tokens": 0}
            }}),
            Vec::<&str>::new(),
            false,
        ),
        (
            "anthropic exclusive input with cache > input_tokens and thinking == output",
            "anthropic",
            json!({"usage": {
                "input_tokens": 3, "output_tokens": 7,
                "cache_read_input_tokens": 5, "cache_creation_input_tokens": 2,
                "cache_creation": {"ephemeral_5m_input_tokens": 2, "ephemeral_1h_input_tokens": 0},
                "output_tokens_details": {"thinking_tokens": 7},
                "service_tier": "standard", "inference_geo": "global"
            }}),
            Vec::<&str>::new(),
            false,
        ),
        (
            "anthropic zero output and zero thinking",
            "anthropic",
            json!({"usage": {
                "input_tokens": 0, "output_tokens": 0,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
                "output_tokens_details": {"thinking_tokens": 0},
                "service_tier": "standard", "inference_geo": "global"
            }}),
            Vec::<&str>::new(),
            false,
        ),
    ];
    for (name, provider, body, expected_notes, expected_unknown) in valid_boundaries {
        let u = accounting::usage(provider, &body, false);
        let n = accounting::reply_notes(provider, &body, false);
        assert_eq!(labels(provider, &body), expected_notes, "{name}");
        assert_eq!(u.unknown_categories, expected_unknown, "{name}");
        assert!(accounting::counts_reliable(&u, &n), "{name}");
        let p = sample_price(provider);
        assert!(calculate(Some(&p), p.valid_from, &u).is_ok(), "{name}");
    }

    // Invalid subset relations and overflows must emit fixed notes, set
    // unknown_categories, and mark counts unreliable.
    let invalid_cases = [
        (
            "openai reasoning > completion",
            "openai",
            false,
            json!({"service_tier": "default", "usage": {
                "prompt_tokens": 24, "completion_tokens": 9, "total_tokens": 33,
                "prompt_tokens_details": {"cached_tokens": 0},
                "completion_tokens_details": {"reasoning_tokens": 10}
            }}),
            "output_detail",
            true,
        ),
        (
            "openai cached > prompt",
            "openai",
            false,
            json!({"service_tier": "default", "usage": {
                "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
                "prompt_tokens_details": {"cached_tokens": 11, "cache_write_tokens": 0},
                "completion_tokens_details": {"reasoning_tokens": 0}
            }}),
            "input_detail",
            true,
        ),
        (
            "openai cached + cache_write > prompt",
            "openai",
            false,
            json!({"service_tier": "default", "usage": {
                "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
                "prompt_tokens_details": {"cached_tokens": 6, "cache_write_tokens": 5},
                "completion_tokens_details": {"reasoning_tokens": 0}
            }}),
            "input_detail",
            true,
        ),
        (
            "openai cached + cache_write overflow",
            "openai",
            false,
            json!({"service_tier": "default", "usage": {
                "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
                "prompt_tokens_details": {"cached_tokens": u64::MAX, "cache_write_tokens": 1},
                "completion_tokens_details": {"reasoning_tokens": 0}
            }}),
            "input_detail",
            true,
        ),
        (
            "openai cached + cache_write overflow with absent prompt_tokens",
            "openai",
            false,
            json!({"service_tier": "default", "usage": {
                "completion_tokens": 5,
                "prompt_tokens_details": {"cached_tokens": u64::MAX, "cache_write_tokens": 1}
            }}),
            "input_detail",
            false,
        ),
        (
            "openai zero prompt with cached 1",
            "openai",
            false,
            json!({"service_tier": "default", "usage": {
                "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0,
                "prompt_tokens_details": {"cached_tokens": 1}
            }}),
            "input_detail",
            true,
        ),
        (
            "openai embedding with nonzero reasoning_tokens",
            "openai",
            true,
            json!({"usage": {
                "prompt_tokens": 7, "total_tokens": 7,
                "completion_tokens_details": {"reasoning_tokens": 1}
            }}),
            "output_detail",
            true,
        ),
        (
            "openai input + output overflow without total_tokens",
            "openai",
            false,
            json!({"service_tier": "default", "usage": {
                "prompt_tokens": u64::MAX, "completion_tokens": 1
            }}),
            "total_tokens",
            false,
        ),
        (
            "anthropic thinking > output",
            "anthropic",
            false,
            json!({"usage": {
                "input_tokens": 26, "output_tokens": 7,
                "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0,
                "output_tokens_details": {"thinking_tokens": 8},
                "service_tier": "standard", "inference_geo": "global"
            }}),
            "output_detail",
            true,
        ),
        (
            "anthropic zero output with thinking 1",
            "anthropic",
            false,
            json!({"usage": {
                "input_tokens": 10, "output_tokens": 0,
                "output_tokens_details": {"thinking_tokens": 1},
                "service_tier": "standard", "inference_geo": "global"
            }}),
            "output_detail",
            true,
        ),
        (
            "anthropic exclusive input + cache_read overflow",
            "anthropic",
            false,
            json!({"usage": {
                "input_tokens": u64::MAX, "output_tokens": 3,
                "cache_read_input_tokens": 1, "cache_creation_input_tokens": 0,
                "service_tier": "standard", "inference_geo": "global"
            }}),
            "input_detail",
            false,
        ),
        (
            "anthropic cache_read + cache_write overflow with absent input_tokens",
            "anthropic",
            false,
            json!({"usage": {
                "output_tokens": 3,
                "cache_read_input_tokens": u64::MAX, "cache_creation_input_tokens": 1,
                "service_tier": "standard", "inference_geo": "global"
            }}),
            "input_detail",
            false,
        ),
        (
            "anthropic input + output overflow",
            "anthropic",
            false,
            json!({"usage": {
                "input_tokens": u64::MAX, "output_tokens": 1,
                "service_tier": "standard", "inference_geo": "global"
            }}),
            "total_tokens",
            false,
        ),
    ];

    let mut wrong = Vec::new();
    for (name, provider, embedding, body, expected_note, expect_calc_err) in invalid_cases {
        let u = accounting::usage(provider, &body, embedding);
        let n = accounting::reply_notes(provider, &body, embedding);
        let got_labels: Vec<_> = n.iter().map(|note| note.label()).collect();
        let reliable = accounting::counts_reliable(&u, &n);
        let p = sample_price(provider);
        let calc = calculate(Some(&p), p.valid_from, &u);
        if !got_labels.contains(&expected_note)
            || !u.unknown_categories
            || reliable
            || (expect_calc_err && calc.is_ok())
        {
            wrong.push(format!(
                "{name}: notes={got_labels:?} unknown={} reliable={reliable} calc={calc:?}",
                u.unknown_categories
            ));
        }
    }

    // Non-object prompt_tokens_details must not invent cache_write = Some(0).
    let non_obj_details = json!({"service_tier": "default", "usage": {
        "prompt_tokens": 10, "completion_tokens": 5, "prompt_tokens_details": null
    }});
    let non_obj_u = accounting::usage("openai", &non_obj_details, false);
    if non_obj_u.cache_write.is_some() || non_obj_u.cache_read.is_some() {
        wrong.push(format!(
            "openai prompt_tokens_details null invented cache counts: read={:?} write={:?}",
            non_obj_u.cache_read, non_obj_u.cache_write
        ));
    }

    // Incomplete parent counts stay None without inventing zeroes.
    let missing_prompt = json!({"service_tier": "default", "usage": {
        "completion_tokens": 10,
        "prompt_tokens_details": {"cached_tokens": 5}
    }});
    let mp_u = accounting::usage("openai", &missing_prompt, false);
    let mp_n = accounting::reply_notes("openai", &missing_prompt, false);
    assert_eq!((mp_u.input, mp_u.cache_read), (None, Some(5)));
    assert!(!accounting::counts_reliable(&mp_u, &mp_n));

    let missing_output = json!({"usage": {
        "input_tokens": 10,
        "output_tokens_details": {"thinking_tokens": 5},
        "service_tier": "standard", "inference_geo": "global"
    }});
    let mo_u = accounting::usage("anthropic", &missing_output, false);
    let mo_n = accounting::reply_notes("anthropic", &missing_output, false);
    assert_eq!((mo_u.output, mo_u.reasoning), (None, Some(5)));
    assert!(!accounting::counts_reliable(&mo_u, &mo_n));

    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A count that is missing, a detail that is not stated and a tool request each
/// have their own label. None of them alone makes a price unknown. Text counts
/// do, because the reply does not say how they relate to the other parts.
/// A total is compared only when both counts are there.
#[test]
fn missing_counts_tool_requests_and_text_counts_have_their_own_labels() {
    let call =
        json!([{"id": "c", "type": "function", "function": {"name": "f", "arguments": "{}"}}]);
    let block = |kind: &str| Some(json!([{"type": "text", "text": "42"}, {"type": kind}]));
    let rows = [
        (
            "openai",
            "/usage/prompt_tokens",
            None,
            "input_count",
            false,
            false,
        ),
        (
            "openai",
            "/usage/prompt_tokens",
            Some(json!("24")),
            "input_count",
            false,
            false,
        ),
        (
            "openai",
            "/usage/completion_tokens",
            None,
            "output_count",
            false,
            false,
        ),
        (
            "anthropic",
            "/usage/input_tokens",
            None,
            "input_count",
            false,
            false,
        ),
        (
            "anthropic",
            "/usage/input_tokens",
            Some(Value::Null),
            "input_count",
            false,
            false,
        ),
        (
            "anthropic",
            "/usage/output_tokens",
            Some(json!(-1)),
            "output_count",
            false,
            false,
        ),
        (
            "anthropic",
            "/usage/cache_read_input_tokens",
            Some(Value::Null),
            "input_detail",
            true,
            false,
        ),
        (
            "anthropic",
            "/usage/cache_read_input_tokens",
            Some(json!("5")),
            "input_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details",
            None,
            "input_detail_not_stated",
            false,
            true,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details/cached_tokens",
            None,
            "input_detail_not_stated",
            false,
            true,
        ),
        (
            "openai",
            "/usage/completion_tokens_details",
            None,
            "output_detail_not_stated",
            false,
            true,
        ),
        (
            "openai",
            "/usage/completion_tokens_details/reasoning_tokens",
            None,
            "output_detail_not_stated",
            false,
            true,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details/text_tokens",
            Some(json!(24)),
            "text_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/completion_tokens_details/text_tokens",
            Some(json!(3)),
            "text_detail",
            true,
            false,
        ),
        (
            "openai",
            "/usage/prompt_tokens_details/text_tokens",
            Some(json!(0)),
            "",
            false,
            true,
        ),
        (
            "openai",
            "/usage/completion_tokens_details/text_tokens",
            Some(json!("3")),
            "output_detail",
            true,
            false,
        ),
        (
            "openai",
            "/choices/0/message/tool_calls",
            Some(call),
            "tool_use",
            false,
            true,
        ),
        (
            "openai",
            "/choices/0/message/tool_calls",
            Some(json!([])),
            "",
            false,
            true,
        ),
        (
            "openai",
            "/choices/0/message/tool_calls",
            Some(Value::Null),
            "",
            false,
            true,
        ),
        (
            "openai",
            "/choices/0/message/function_call",
            Some(json!({"name": "f"})),
            "tool_use",
            false,
            true,
        ),
        (
            "openai",
            "/choices/0/message/function_call",
            Some(Value::Null),
            "",
            false,
            true,
        ),
        (
            "openai",
            "/choices/0/finish_reason",
            Some(json!("tool_calls")),
            "tool_use",
            false,
            true,
        ),
        (
            "openai",
            "/choices/0/finish_reason",
            Some(json!("function_call")),
            "tool_use",
            false,
            true,
        ),
        (
            "anthropic",
            "/stop_reason",
            Some(json!("tool_use")),
            "tool_use",
            false,
            true,
        ),
        (
            "anthropic",
            "/content",
            block("tool_use"),
            "tool_use",
            false,
            true,
        ),
        (
            "anthropic",
            "/content",
            block("server_tool_use"),
            "tool_use",
            false,
            true,
        ),
        (
            "anthropic",
            "/content",
            block("mcp_tool_use"),
            "tool_use",
            false,
            true,
        ),
        ("anthropic", "/content", block("thinking"), "", false, true),
        (
            "openai",
            "/choices/0/finish_reason",
            Some(json!("refusal")),
            "refusal",
            false,
            true,
        ),
    ];
    let mut wrong = Vec::new();
    for (provider, pointer, value, label, unknown, reliable) in rows {
        let got = with(provider, pointer, value.clone());
        let expected: Vec<&str> = Some(label).filter(|l| !l.is_empty()).into_iter().collect();
        if got != (expected, unknown, reliable) {
            wrong.push(format!(
                "{provider} {pointer} {value:?}: {got:?}, expected {label:?} {unknown} {reliable}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
