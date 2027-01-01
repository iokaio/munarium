// SPDX-License-Identifier: Apache-2.0
//! What a reply settles in the token budgets when its price is unknown. Each
//! reply comes from a loopback provider through the shared gateway.
use super::*;
use crate::providers_api::{op_complete, usage_tests::test_state_with_auth};
use munarium_core::provider::{CompletionEstimate, CompletionRequest};
use serde_json::{json, Value};

const RESERVED: u64 = 5_000;

/// The settled daily-budget evidence of one completion that reserved `RESERVED`.
async fn settle_reply(provider: &str, reply: Value) -> (u64, UsageEvidence) {
    let app = axum::Router::new().fallback(move || {
        let reply = reply.clone();
        async move { Json(reply) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    std::env::set_var("MUNARIUM_TEST_SETTLEMENT_KEY", "fictional");

    let request = |max_tokens: u32| CompletionRequest {
        model: "fixture".into(),
        system: None,
        prompt: "test".into(),
        max_tokens,
        temperature: None,
        tools: None,
    };
    let input = CompletionEstimate::for_request(&request(4_000), None)
        .unwrap()
        .input;
    let max_tokens = RESERVED - input;

    let state = test_state_with_auth(None, crate::config::AuthMode::Disabled).await;
    let tenant = format!("settlement-{}", uuid::Uuid::new_v4());
    let yaml = format!("apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: fixture}}\nspec:\n  provider: {provider}\n  endpoint: {endpoint}\n  credentialRef: {{env: MUNARIUM_TEST_SETTLEMENT_KEY}}\n  models: {{fast: fixture}}\n  budgets: {{dailyTotalTokens: 100000}}\n");
    state.providers.apply(&tenant, &yaml).await.unwrap();
    let store = state.store_for(&tenant).await.unwrap();
    op_complete(
        &state.provider_calls,
        &tenant,
        store.as_ref(),
        "fixture",
        serde_json::from_value(
            json!({"model": "fixture", "prompt": "test", "max_tokens": max_tokens}),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    server.abort();

    let day = state.budgets().ledger(&tenant).await.unwrap()[0]
        .day
        .clone();
    let rows = state
        .budgets()
        .evidence_for_day(&tenant, &day)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].original_units, Some(RESERVED));
    (rows[0].accounted_units, rows[0].usage.unwrap())
}

/// 40 input and 14 output tokens, with nothing unusual.
fn reply(provider: &str) -> Value {
    if provider == "anthropic" {
        json!({
            "type": "message", "model": "fixture", "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "ok"}],
            "usage": {"input_tokens": 40, "output_tokens": 14}
        })
    } else {
        json!({
            "model": "fixture",
            "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}],
            "usage": {"prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54}
        })
    }
}

/// The price of another service tier is unknown. The counts are not.
#[tokio::test]
async fn an_unknown_price_alone_does_not_charge_the_estimate() {
    let mut wrong = Vec::new();
    for provider in ["openai", "openrouter", "anthropic"] {
        let standard = reply(provider);
        let mut priority = standard.clone();
        if provider == "anthropic" {
            priority["usage"]["service_tier"] = json!("priority");
        } else {
            priority["service_tier"] = json!("priority");
        }
        for (label, body) in [("standard", standard), ("priority", priority)] {
            let (settled, evidence) = settle_reply(provider, body).await;
            println!(
                "{provider} {label}: reserved {RESERVED}, settled {settled} ({:?})",
                evidence.source
            );
            if (settled, evidence.source) != (54, UsageSource::ProviderReported) {
                wrong.push(format!(
                    "{provider} {label}: {settled} {:?}",
                    evidence.source
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "expected 54 reported tokens: {wrong:#?}");
}

fn sample_price(provider: &str) -> PriceSnapshot {
    serde_json::from_value(json!({
        "id": "fictional",
        "provider": provider,
        "route": "a".repeat(64),
        "model": "fixture",
        "currency": "USD",
        "valid_from": "2026-01-01T00:00:00Z",
        "valid_until": "2099-01-01T00:00:00Z",
        "basis": "inclusive",
        "rates": {
            "input": {"micro_units": 100_000, "per_tokens": 1_000_000},
            "output": {"micro_units": 500_000, "per_tokens": 1_000_000}
        }
    }))
    .unwrap()
}

/// MCP settlement and the daily attempt budget keep reliable counts usable when
/// only the price of a recognized billing class is unknown, while price stays
/// unknown. Unreliable counts keep the full estimate when their sum is at or below
/// the reservation, and every such sum tested here is below it. A reply without
/// usage has no sum and also keeps the estimate. The monetary ledger row stays
/// pinned at the estimate under `MoneyStore::observe`'s shared rule. Other tests
/// cover larger sums and sums that overflow `u64`.
#[test]
fn mcp_and_native_settlement_separate_price_unknown_from_unreliable_counts() {
    use munarium_core::money::calculate;
    use munarium_providers::accounting;

    let price_only_cases = [
        (
            "openai priority tier",
            "openai",
            json!({
                "service_tier": "priority",
                "usage": {"prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54}
            }),
        ),
        (
            "custom endpoint tier string",
            "openai",
            json!({
                "service_tier": "enterprise-custom",
                "usage": {"prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54}
            }),
        ),
        (
            "openai null cached_tokens",
            "openai",
            json!({
                "service_tier": "default",
                "usage": {
                    "prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54,
                    "prompt_tokens_details": {"cached_tokens": null}
                }
            }),
        ),
        (
            "openai null reasoning_tokens",
            "openai",
            json!({
                "service_tier": "default",
                "usage": {
                    "prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54,
                    "completion_tokens_details": {"reasoning_tokens": null}
                }
            }),
        ),
        (
            "openai null total_tokens",
            "openai",
            json!({
                "service_tier": "default",
                "usage": {"prompt_tokens": 40, "completion_tokens": 14, "total_tokens": null}
            }),
        ),
        (
            "openai cache_write_tokens",
            "openai",
            json!({
                "service_tier": "default",
                "usage": {
                    "prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54,
                    "prompt_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 5}
                }
            }),
        ),
        (
            "anthropic priority tier",
            "anthropic",
            json!({"usage": {"input_tokens": 40, "output_tokens": 14, "service_tier": "priority"}}),
        ),
        (
            "anthropic regional geo",
            "anthropic",
            json!({"usage": {"input_tokens": 40, "output_tokens": 14, "inference_geo": "us"}}),
        ),
        (
            "anthropic fast speed",
            "anthropic",
            json!({"usage": {"input_tokens": 40, "output_tokens": 14, "speed": "fast"}}),
        ),
        (
            "anthropic consistent one-hour cache write",
            "anthropic",
            json!({"usage": {
                "input_tokens": 25, "output_tokens": 14,
                "cache_creation_input_tokens": 15,
                "cache_creation": {"ephemeral_5m_input_tokens": 5, "ephemeral_1h_input_tokens": 10}
            }}),
        ),
    ];

    for (label, provider, body) in price_only_cases {
        let usage = accounting::usage(provider, &body, false);
        let notes = accounting::reply_notes(provider, &body, false);
        assert!(usage.unknown_categories, "{label}: price must stay unknown");
        let price = sample_price(provider);
        let calc = calculate(Some(&price), price.valid_from, &usage).unwrap();
        assert_eq!(
            calc.micro_units, None,
            "{label}: micro_units must stay None"
        );
        assert!(calc.unknown_categories, "{label}: calc unknown_categories");

        assert_eq!(
            mcp_settled_tokens(&usage, &notes, RESERVED),
            Some(54),
            "{label}: MCP"
        );
        let ev = native_budget_evidence(&usage, &notes);
        assert_eq!(
            ev.source,
            UsageSource::ProviderReported,
            "{label}: native source"
        );
        assert_eq!(
            ev.accounted_units(RESERVED).unwrap(),
            54,
            "{label}: native units"
        );
        // MoneyStore::observe accepts no less than the estimate while a
        // category is unknown.
        assert_eq!(
            monetary_accounted_units(&usage, RESERVED),
            Some(RESERVED),
            "{label}: monetary row stays at estimate"
        );
    }

    let conservative_cases = [
        (
            "openai mismatched total_tokens",
            "openai",
            json!({"usage": {"prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 999}}),
            UsageSource::Malformed,
        ),
        (
            "openai empty service_tier",
            "openai",
            json!({"service_tier": "", "usage": {"prompt_tokens": 40, "completion_tokens": 14}}),
            UsageSource::Malformed,
        ),
        (
            "openai non-string service_tier",
            "openai",
            json!({"service_tier": 1, "usage": {"prompt_tokens": 40, "completion_tokens": 14}}),
            UsageSource::Malformed,
        ),
        (
            "openai null prompt_tokens_details",
            "openai",
            json!({"usage": {"prompt_tokens": 40, "completion_tokens": 14, "prompt_tokens_details": null}}),
            UsageSource::Malformed,
        ),
        (
            "openai string cached_tokens",
            "openai",
            json!({"usage": {"prompt_tokens": 40, "completion_tokens": 14, "prompt_tokens_details": {"cached_tokens": "4"}}}),
            UsageSource::Malformed,
        ),
        (
            "openai null cache_write_tokens",
            "openai",
            json!({"usage": {"prompt_tokens": 40, "completion_tokens": 14, "prompt_tokens_details": {"cache_write_tokens": null}}}),
            UsageSource::Malformed,
        ),
        (
            "openai nonzero audio_tokens",
            "openai",
            json!({"usage": {"prompt_tokens": 40, "completion_tokens": 14, "completion_tokens_details": {"audio_tokens": 1}}}),
            UsageSource::Malformed,
        ),
        (
            "openai unlisted usage field",
            "openai",
            json!({"usage": {"prompt_tokens": 40, "completion_tokens": 14, "extra_tokens": 1}}),
            UsageSource::Malformed,
        ),
        (
            "openai missing usage",
            "openai",
            json!({}),
            UsageSource::Missing,
        ),
        (
            "anthropic null service_tier",
            "anthropic",
            json!({"usage": {"input_tokens": 40, "output_tokens": 14, "service_tier": null}}),
            UsageSource::Malformed,
        ),
        (
            "anthropic null inference_geo",
            "anthropic",
            json!({"usage": {"input_tokens": 40, "output_tokens": 14, "inference_geo": null}}),
            UsageSource::Malformed,
        ),
        (
            "anthropic null speed",
            "anthropic",
            json!({"usage": {"input_tokens": 40, "output_tokens": 14, "speed": null}}),
            UsageSource::Malformed,
        ),
        (
            "anthropic null cache_creation",
            "anthropic",
            json!({"usage": {"input_tokens": 40, "output_tokens": 14, "cache_creation": null}}),
            UsageSource::Malformed,
        ),
        (
            "anthropic null output_tokens_details",
            "anthropic",
            json!({"usage": {"input_tokens": 40, "output_tokens": 14, "output_tokens_details": null}}),
            UsageSource::Malformed,
        ),
        (
            "anthropic nonzero server_tool_use",
            "anthropic",
            json!({"usage": {
                "input_tokens": 40, "output_tokens": 14,
                "server_tool_use": {"web_search_requests": 1, "web_fetch_requests": 0}
            }}),
            UsageSource::Malformed,
        ),
        (
            "anthropic mismatched cache_creation",
            "anthropic",
            json!({"usage": {
                "input_tokens": 40, "output_tokens": 14,
                "cache_creation_input_tokens": 10,
                "cache_creation": {"ephemeral_5m_input_tokens": 4, "ephemeral_1h_input_tokens": 0}
            }}),
            UsageSource::Malformed,
        ),
    ];

    for (label, provider, body, expected_source) in conservative_cases {
        let usage = accounting::usage(provider, &body, false);
        let notes = accounting::reply_notes(provider, &body, false);
        assert_eq!(
            mcp_settled_tokens(&usage, &notes, RESERVED),
            None,
            "{label}: MCP"
        );
        let ev = native_budget_evidence(&usage, &notes);
        assert_eq!(ev.source, expected_source, "{label}: native source");
        assert_eq!(
            ev.accounted_units(RESERVED).unwrap(),
            RESERVED,
            "{label}: native retains estimate"
        );
        assert_eq!(
            monetary_accounted_units(&usage, RESERVED),
            Some(RESERVED),
            "{label}: monetary retains estimate"
        );
    }

    // Legacy finish callback (no notes) keeps unknown_categories conservative.
    let legacy_usage = MoneyUsage {
        input: Some(40),
        output: Some(14),
        unknown_categories: true,
        ..Default::default()
    };
    assert_eq!(mcp_settled_tokens(&legacy_usage, &[], RESERVED), None);
    let legacy_ev = native_budget_evidence(&legacy_usage, &[]);
    assert_eq!(legacy_ev.source, UsageSource::Malformed);
    assert_eq!(legacy_ev.accounted_units(RESERVED).unwrap(), RESERVED);
    assert_eq!(
        monetary_accounted_units(&legacy_usage, RESERVED),
        Some(RESERVED)
    );
}

/// A part larger than its total makes the counts unreliable and never produces a
/// price. Both counts are present here and their sum is below the reservation, so
/// the daily budget and MCP settlement keep the full estimate. Larger, missing and
/// overflowing sums are separate cases with their own tests.
#[tokio::test]
async fn a_part_larger_than_its_total_keeps_the_estimate() {
    use munarium_core::money::calculate;
    use munarium_providers::accounting;

    // Equality boundaries still settle at 54 reported tokens.
    let valid_equality = [
        (
            "anthropic thinking == output",
            "anthropic",
            json!({
                "type": "message", "model": "fixture", "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "ok"}],
                "usage": {
                    "input_tokens": 40, "output_tokens": 14,
                    "output_tokens_details": {"thinking_tokens": 14}
                }
            }),
        ),
        (
            "openai cached == prompt and reasoning == completion",
            "openai",
            json!({
                "model": "fixture", "service_tier": "default",
                "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}],
                "usage": {
                    "prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54,
                    "prompt_tokens_details": {"cached_tokens": 40},
                    "completion_tokens_details": {"reasoning_tokens": 14}
                }
            }),
        ),
    ];
    for (label, provider, body) in valid_equality {
        let (settled, ev) = settle_reply(provider, body.clone()).await;
        assert_eq!(
            (settled, ev.source),
            (54, UsageSource::ProviderReported),
            "{label}: native"
        );
        let usage = accounting::usage(provider, &body, false);
        let notes = accounting::reply_notes(provider, &body, false);
        assert_eq!(
            mcp_settled_tokens(&usage, &notes, RESERVED),
            Some(54),
            "{label}: MCP"
        );
    }

    // Subsets exceeding parent totals must keep RESERVED (5,000) and fail calculate().
    let invalid_subsets = [
        (
            "anthropic thinking > output",
            "anthropic",
            json!({
                "type": "message", "model": "fixture", "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "ok"}],
                "usage": {
                    "input_tokens": 49, "output_tokens": 7,
                    "output_tokens_details": {"thinking_tokens": 8}
                }
            }),
        ),
        (
            "openai cached > prompt",
            "openai",
            json!({
                "model": "fixture", "service_tier": "default",
                "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}],
                "usage": {
                    "prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54,
                    "prompt_tokens_details": {"cached_tokens": 41}
                }
            }),
        ),
        (
            "openai cached + cache_write > prompt",
            "openai",
            json!({
                "model": "fixture", "service_tier": "default",
                "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}],
                "usage": {
                    "prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54,
                    "prompt_tokens_details": {"cached_tokens": 25, "cache_write_tokens": 16}
                }
            }),
        ),
        (
            "openai reasoning > completion",
            "openai",
            json!({
                "model": "fixture", "service_tier": "default",
                "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}],
                "usage": {
                    "prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54,
                    "completion_tokens_details": {"reasoning_tokens": 15}
                }
            }),
        ),
    ];

    let mut wrong = Vec::new();
    for (label, provider, body) in invalid_subsets {
        let (settled, ev) = settle_reply(provider, body.clone()).await;
        let usage = accounting::usage(provider, &body, false);
        let notes = accounting::reply_notes(provider, &body, false);
        let mcp = mcp_settled_tokens(&usage, &notes, RESERVED);
        let price = sample_price(provider);
        let calc = calculate(Some(&price), price.valid_from, &usage);
        println!(
            "{label}: reserved {RESERVED}, settled {settled} ({:?}), mcp={mcp:?}, notes={notes:?}",
            ev.source
        );
        if settled != RESERVED
            || ev.source != UsageSource::Malformed
            || mcp.is_some()
            || calc.is_ok()
        {
            wrong.push(format!(
                "{label}: settled={settled} source={:?} mcp={mcp:?} calc={calc:?}",
                ev.source
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// What settling one MCP attempt asked the database to store.
#[derive(Debug, Clone, Copy, PartialEq)]
enum McpCharge {
    /// `settled` at these tokens.
    Tokens(u64),
    /// `uncertain`, so the reserved bound stays charged.
    Bound,
}

/// A pool for one settlement. It answers the statement on loopback as a database
/// connection would and records the attempt and charge. It runs no SQL.
async fn recording_pool(
    bound: u64,
    fail_execute: bool,
) -> (
    sqlx::PgPool,
    tokio::sync::mpsc::UnboundedReceiver<(String, McpCharge)>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn message(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut m = vec![tag];
        m.extend((body.len() as i32 + 4).to_be_bytes());
        m.extend(body);
        m
    }
    /// The bytes up to the next zero, and the rest after it.
    fn text(bytes: &[u8]) -> (String, &[u8]) {
        let end = bytes.iter().position(|b| *b == 0).unwrap();
        (
            String::from_utf8(bytes[..end].to_vec()).unwrap(),
            &bytes[end + 1..],
        )
    }
    const READY: &[u8] = b"Z\0\0\0\x05I";
    const INT8_COLUMN: &[u8] = b"\0\x01excess\0\0\0\0\0\0\0\0\0\0\x14\0\x08\xff\xff\xff\xff\0\0";

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "postgres://test:test@{}/test?sslmode=disable",
        listener.local_addr().unwrap()
    );
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy(&url)
        .unwrap();
    let (record, recorded) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let startup = stream.read_i32().await.unwrap() as usize - 4;
        stream.read_exact(&mut vec![0; startup]).await.unwrap();
        stream.write_all(&message(b'R', &[0; 4])).await.unwrap();
        stream.write_all(READY).await.unwrap();

        let mut settles = false;
        let mut excess = 0;
        while let Ok(tag) = stream.read_u8().await {
            let length = stream.read_i32().await.unwrap() as usize - 4;
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            let mut parameters = Vec::new();
            let reply = match tag {
                // Parse: name, statement, then the parameter types.
                b'P' => {
                    let (sql, types) = text(text(&body).1);
                    settles = sql.contains("state = 'settled'");
                    assert!(settles || sql.contains("state = 'uncertain'"), "{sql}");
                    parameters = types.to_vec();
                    message(b'1', &[])
                }
                b'D' => Vec::new(),
                // Bind: portal, name, format codes, then each value with its length.
                b'B' => {
                    let mut rest = text(text(&body).1).1;
                    let format_count = rest.read_i16().await.unwrap() as usize;
                    rest = &rest[format_count * 2..];
                    let count = rest.read_i16().await.unwrap();
                    let mut values = Vec::new();
                    for _ in 0..count {
                        let mut value = vec![0; rest.read_i32().await.unwrap() as usize];
                        rest.read_exact(&mut value).await.unwrap();
                        values.push(value);
                    }
                    let charge = if settles {
                        let raw = i64::from_be_bytes(values[1][..].try_into().unwrap());
                        assert!(raw >= 0, "negative settled_units: {raw}");
                        let units = raw as u64;
                        excess = units.saturating_sub(bound) as i64;
                        McpCharge::Tokens(units)
                    } else {
                        McpCharge::Bound
                    };
                    let attempt = String::from_utf8(values.remove(0)).unwrap();
                    record.send((attempt, charge)).unwrap();
                    message(b'2', &[])
                }
                b'E' if fail_execute => {
                    message(b'E', b"SERROR\0C40001\0Msimulated settlement failure\0\0")
                }
                b'E' if settles => {
                    let mut row = vec![0, 1, 0, 0, 0, 8];
                    row.extend(excess.to_be_bytes());
                    [message(b'D', &row), message(b'C', b"SELECT 1\0")].concat()
                }
                b'E' => message(b'C', b"UPDATE 1\0"),
                b'C' => message(b'3', &[]),
                b'S' => READY.to_vec(),
                b'X' => break,
                other => panic!("unexpected message {:?}", other as char),
            };
            stream.write_all(&reply).await.unwrap();
            if tag == b'P' {
                let columns = if settles {
                    message(b'T', INT8_COLUMN)
                } else {
                    message(b'n', &[])
                };
                let described = [message(b't', &parameters), columns].concat();
                stream.write_all(&described).await.unwrap();
            }
        }
    });
    (pool, recorded)
}

/// The native estimate. It differs from the MCP bound so that neither can stand
/// in for the other.
const ESTIMATE: u64 = 4_000;

async fn mcp_observer(
    provider: &str,
    bound: u64,
    fail_execute: bool,
) -> (
    Observer,
    Arc<AppState>,
    Arc<crate::mcp_generation::CallContext>,
    tokio::sync::mpsc::UnboundedReceiver<(String, McpCharge)>,
) {
    let state = test_state_with_auth(None, crate::config::AuthMode::Disabled).await;
    let (pool, recorded) = recording_pool(bound, fail_execute).await;
    let context = Arc::new(crate::mcp_generation::CallContext {
        tenant: "tenant".into(),
        invocation_id: "invocation".into(),
        paid_enabled: true,
        policy: Err("not used after admission".into()),
        admitted: Default::default(),
        settlement_failed: Default::default(),
    });
    let attempt = crate::mcp_generation::Attempt {
        attempt_id: "mga-fixture".into(),
    };
    let observer = Observer {
        store: None,
        budgets: state.budgets().clone(),
        config: "fixture".into(),
        limit: None,
        reservations: Default::default(),
        admitted: Default::default(),
        tenant: "tenant".into(),
        invocation: "invocation".into(),
        provider: provider.into(),
        model: "fixture".into(),
        estimate: ESTIMATE,
        mcp: Some((
            context.clone(),
            bound,
            crate::replica_fleet::McpPolicyIdentity::new(
                &state.fleet,
                &state.mcp.settings.generation,
            ),
        )),
        mcp_attempts: tokio::sync::Mutex::new([("attempt".to_string(), attempt)].into()),
        pool: Some(pool),
        metrics: state.metrics.clone(),
    };
    (observer, state, context, recorded)
}

/// Finish one attempt with explicit usage and notes through the observer.
async fn observe_mcp_usage(
    provider: &str,
    usage: MoneyUsage,
    notes: &[ReplyNote],
) -> (McpCharge, u64) {
    let (observer, state, _context, mut recorded) = mcp_observer(provider, RESERVED, false).await;
    observer
        .finish_with_notes("attempt", usage, notes)
        .await
        .unwrap();

    let (attempt, charge) = recorded.try_recv().expect("the attempt was not settled");
    assert_eq!(attempt, "mga-fixture");
    assert!(recorded.try_recv().is_err(), "settled more than once");
    let excess = state
        .metrics
        .counter_sum("munarium_mcp_generation_excess_tokens_total", "");
    (charge, excess)
}

/// Finish one attempt the way a provider adapter does. Returns the MCP charge
/// and the excess metric.
async fn observe_mcp_reply(provider: &str, body: &Value) -> (McpCharge, u64) {
    use munarium_providers::accounting;
    observe_mcp_usage(
        provider,
        accounting::usage(provider, body, false),
        &accounting::reply_notes(provider, body, false),
    )
    .await
}

/// A reply that contradicts itself is charged at least the bound, and its
/// reported sum when that is larger. This goes through the observer, so it also
/// fails when the observer settles without the reply's notes or its own bound.
#[tokio::test]
async fn the_observer_charges_mcp_the_larger_of_bound_and_contradictory_sum() {
    use munarium_core::money::calculate;
    use munarium_providers::accounting;

    let counts = |input: u64, output: u64| {
        json!({"service_tier": "default", "usage": {
            "prompt_tokens": input, "completion_tokens": output, "total_tokens": input + output
        }})
    };
    let mut wrong = Vec::new();
    for (input, output, contradictory) in [
        (3_500, 1_000, McpCharge::Bound),
        (4_000, 1_000, McpCharge::Bound),
        (90_000, 9_000, McpCharge::Tokens(99_000)),
    ] {
        let sum = input + output;
        let mut priority = counts(input, output);
        priority["service_tier"] = json!("priority");
        let mut total = counts(input, output);
        total["usage"]["total_tokens"] = json!(sum + 1);
        let mut reasoning = counts(input, output);
        reasoning["usage"]["completion_tokens_details"] = json!({"reasoning_tokens": output + 1});
        for (label, body, expected) in [
            ("priority tier", priority, McpCharge::Tokens(sum)),
            ("wrong total", total, contradictory),
            ("reasoning above output", reasoning, contradictory),
        ] {
            let excess = match expected {
                McpCharge::Tokens(n) => n.saturating_sub(RESERVED),
                McpCharge::Bound => 0,
            };
            let observed = observe_mcp_reply("openai", &body).await;
            let usage = accounting::usage("openai", &body, false);
            let notes = accounting::reply_notes("openai", &body, false);
            let native_expected = match expected {
                McpCharge::Tokens(n) => n,
                McpCharge::Bound => RESERVED.max(sum),
            };
            let native_units = native_budget_evidence(&usage, &notes)
                .accounted_units(RESERVED)
                .unwrap();
            let price = sample_price("openai");
            let calc = calculate(Some(&price), price.valid_from, &usage);
            let price_is_unknown = match calc {
                Ok(c) => c.micro_units.is_none() && c.unknown_categories,
                Err(_) => label == "reasoning above output",
            };
            println!(
                "{label}, {sum} reported, {RESERVED} reserved: mcp={observed:?}, native={native_units}"
            );
            if observed != (expected, excess)
                || native_units != native_expected
                || !price_is_unknown
            {
                wrong.push(format!(
                    "{label}, {sum}: mcp={observed:?} (expected {expected:?}, {excess}), native={native_units} (expected {native_expected}), price_unknown={price_is_unknown}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Boundary and lifecycle coverage for MCP observer settlement: missing counts,
/// u64 overflow, sums above i64::MAX, unknown categories above the bound,
/// duplicate finish, settle_unfinished, and failed settlement.
#[tokio::test]
async fn mcp_observer_boundary_and_lifecycle_coverage() {
    use munarium_providers::accounting;

    // 1. One count missing, even when the present count exceeds the bound.
    for (label, body, native_expected) in [
        (
            "missing output with input above bound",
            json!({"usage": {"prompt_tokens": 99_000}}),
            99_000,
        ),
        (
            "missing input with output above bound",
            json!({"usage": {"completion_tokens": 99_000}}),
            99_000,
        ),
        ("both counts missing", json!({}), RESERVED),
    ] {
        let usage = accounting::usage("openai", &body, false);
        let notes = accounting::reply_notes("openai", &body, false);
        assert_eq!(
            mcp_settled_tokens(&usage, &notes, RESERVED),
            None,
            "{label}"
        );
        assert_eq!(
            observe_mcp_reply("openai", &body).await,
            (McpCharge::Bound, 0),
            "{label}: observer"
        );
        assert_eq!(
            native_budget_evidence(&usage, &notes)
                .accounted_units(RESERVED)
                .unwrap(),
            native_expected,
            "{label}: native"
        );
    }

    // 2. u64 overflow retains the bound for both reliable-looking and unreliable inputs.
    for (label, usage, notes) in [
        (
            "u64 overflow without notes",
            MoneyUsage {
                input: Some(u64::MAX),
                output: Some(1),
                ..Default::default()
            },
            vec![],
        ),
        (
            "u64 overflow with unreliable note",
            MoneyUsage {
                input: Some(u64::MAX),
                output: Some(1),
                unknown_categories: true,
                ..Default::default()
            },
            vec![ReplyNote::TotalTokens],
        ),
    ] {
        assert_eq!(
            mcp_settled_tokens(&usage, &notes, RESERVED),
            None,
            "{label}"
        );
        assert_eq!(
            observe_mcp_usage("openai", usage, &notes).await,
            (McpCharge::Bound, 0),
            "{label}: observer"
        );
    }

    // Anthropic input_tokens + cache overflow sets usage.input to None and retains the bound.
    let anthropic_overflow = json!({"usage": {
        "input_tokens": u64::MAX,
        "cache_read_input_tokens": 1,
        "output_tokens": 10
    }});
    assert_eq!(
        observe_mcp_reply("anthropic", &anthropic_overflow).await,
        (McpCharge::Bound, 0),
        "anthropic input+cache overflow"
    );

    // 3. Contradictory sum above i64::MAX passes the u64 sum to settle, which
    // clamps the PostgreSQL BIGINT parameter at i64::MAX.
    let above_i64_max = json!({
        "service_tier": "default",
        "usage": {
            "prompt_tokens": i64::MAX as u64,
            "completion_tokens": 1,
            "total_tokens": 0
        }
    });
    let above_usage = accounting::usage("openai", &above_i64_max, false);
    let above_notes = accounting::reply_notes("openai", &above_i64_max, false);
    assert_eq!(
        mcp_settled_tokens(&above_usage, &above_notes, RESERVED),
        Some(i64::MAX as u64 + 1)
    );
    assert_eq!(
        observe_mcp_reply("openai", &above_i64_max).await,
        (
            McpCharge::Tokens(i64::MAX as u64),
            i64::MAX as u64 - RESERVED
        )
    );

    // 4. Unknown categories settle at the reported sum when it is above the bound.
    // At or below the bound they keep it.
    for (label, provider, body, expected) in [
        (
            "openai unlisted usage field below bound",
            "openai",
            json!({"usage": {"prompt_tokens": 3_500, "completion_tokens": 1_000, "extra_tokens": 1}}),
            (McpCharge::Bound, 0),
        ),
        (
            "openai unlisted usage field at bound",
            "openai",
            json!({"usage": {"prompt_tokens": 4_000, "completion_tokens": 1_000, "extra_tokens": 1}}),
            (McpCharge::Bound, 0),
        ),
        (
            "openai unlisted usage field above bound",
            "openai",
            json!({"usage": {"prompt_tokens": 90_000, "completion_tokens": 9_000, "extra_tokens": 1}}),
            (McpCharge::Tokens(99_000), 94_000),
        ),
        (
            "openai nonzero audio_tokens above bound",
            "openai",
            json!({"usage": {
                "prompt_tokens": 90_000, "completion_tokens": 9_000, "total_tokens": 99_000,
                "completion_tokens_details": {"audio_tokens": 1}
            }}),
            (McpCharge::Tokens(99_000), 94_000),
        ),
        (
            "anthropic thinking above output above bound",
            "anthropic",
            json!({"usage": {
                "input_tokens": 90_000, "output_tokens": 9_000,
                "output_tokens_details": {"thinking_tokens": 9_001}
            }}),
            (McpCharge::Tokens(99_000), 94_000),
        ),
    ] {
        assert_eq!(
            observe_mcp_reply(provider, &body).await,
            expected,
            "{label}"
        );
    }

    // Legacy finish callback (no notes) with unknown_categories keeps the bound at
    // or below it, and charges the sum when above it.
    let legacy_above = MoneyUsage {
        input: Some(90_000),
        output: Some(9_000),
        unknown_categories: true,
        ..Default::default()
    };
    assert_eq!(
        observe_mcp_usage("openai", legacy_above, &[]).await,
        (McpCharge::Tokens(99_000), 94_000)
    );

    // 5. A second finish of the same attempt settles nothing further.
    let (observer, state, _context, mut recorded) = mcp_observer("openai", RESERVED, false).await;
    let body = reply("openai");
    let usage = accounting::usage("openai", &body, false);
    let notes = accounting::reply_notes("openai", &body, false);
    observer
        .finish_with_notes("attempt", usage.clone(), &notes)
        .await
        .unwrap();
    observer
        .finish_with_notes("attempt", usage, &notes)
        .await
        .unwrap();
    assert_eq!(
        recorded.try_recv().unwrap(),
        ("mga-fixture".to_string(), McpCharge::Tokens(54))
    );
    assert!(
        recorded.try_recv().is_err(),
        "second finish must not settle again"
    );
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_mcp_generation_excess_tokens_total", ""),
        0
    );

    // 6. settle_unfinished marks remaining attempts uncertain at their bound once.
    let (observer, _state, _context, mut recorded) = mcp_observer("openai", RESERVED, false).await;
    observer.settle_unfinished().await;
    assert_eq!(
        recorded.try_recv().unwrap(),
        ("mga-fixture".to_string(), McpCharge::Bound)
    );
    observer.settle_unfinished().await;
    assert!(
        recorded.try_recv().is_err(),
        "second settle_unfinished must not settle again"
    );

    // 7. A failed settlement sets settlement_failed on the CallContext without
    // returning an error or incrementing excess.
    let (observer, state, context, mut recorded) = mcp_observer("openai", RESERVED, true).await;
    let over = json!({"service_tier": "priority", "usage": {
        "prompt_tokens": 90_000, "completion_tokens": 9_000, "total_tokens": 99_000
    }});
    observer
        .finish_with_notes(
            "attempt",
            accounting::usage("openai", &over, false),
            &accounting::reply_notes("openai", &over, false),
        )
        .await
        .unwrap();
    assert_eq!(
        recorded.try_recv().unwrap(),
        ("mga-fixture".to_string(), McpCharge::Tokens(99_000))
    );
    assert!(
        context
            .settlement_failed
            .load(std::sync::atomic::Ordering::Acquire),
        "failed settle must mark CallContext.settlement_failed"
    );
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_mcp_generation_excess_tokens_total", ""),
        0
    );
}

/// Nonzero Anthropic server tool counts leave the token counts in doubt and the
/// price unknown. MCP then keeps the bound for a sum at or below it and charges a
/// larger sum. Null Anthropic fields follow the same rule. Zero tool counts, or an
/// unknown price alone, leave the counts reliable.
#[tokio::test]
async fn server_tool_counts_charge_mcp_the_larger_of_bound_and_sum() {
    use munarium_core::money::calculate;
    use munarium_providers::accounting;

    const LARGEST: u64 = i64::MAX as u64;
    let reply = |input: u64, output: u64, searches: u64| {
        json!({"usage": {
            "input_tokens": input, "output_tokens": output,
            "server_tool_use": {"web_search_requests": searches, "web_fetch_requests": 0}
        }})
    };
    let mut priority = reply(3_500, 1_000, 0);
    priority["usage"]["service_tier"] = json!("priority");
    let mut no_output = reply(99_000, 0, 1);
    no_output["usage"]
        .as_object_mut()
        .unwrap()
        .remove("output_tokens");

    let tokens = McpCharge::Tokens;
    let bound = McpCharge::Bound;
    let mut wrong = Vec::new();
    // Reply, reliable counts, MCP charge, MCP excess, daily budget units, price.
    let mut cases = vec![
        (
            "no tool, below the bound",
            reply(3_500, 1_000, 0),
            true,
            tokens(4_500),
            0,
            Some(4_500),
            Some("850".to_string()),
        ),
        (
            "priority tier, below the bound",
            priority,
            true,
            tokens(4_500),
            0,
            Some(4_500),
            None,
        ),
        (
            "one search, below the bound",
            reply(3_500, 1_000, 1),
            false,
            bound,
            0,
            Some(RESERVED),
            None,
        ),
        (
            "one search, at the bound",
            reply(4_000, 1_000, 1),
            false,
            bound,
            0,
            Some(RESERVED),
            None,
        ),
        (
            "one search, one above the bound",
            reply(4_000, 1_001, 1),
            false,
            tokens(5_001),
            1,
            Some(5_001),
            None,
        ),
        (
            "one search, far above the bound",
            reply(90_000, 9_000, 1),
            false,
            tokens(99_000),
            94_000,
            Some(99_000),
            None,
        ),
        (
            "one search, no output count",
            no_output,
            false,
            bound,
            0,
            Some(99_000),
            None,
        ),
        (
            "one search, above BIGINT",
            reply(LARGEST, 1, 1),
            false,
            tokens(LARGEST),
            LARGEST - RESERVED,
            Some(LARGEST + 1),
            None,
        ),
        (
            "one search, above u64",
            reply(u64::MAX, 1, 1),
            false,
            bound,
            0,
            None,
            None,
        ),
    ];
    // Null in either cache count leaves the input unknown, so MCP has no sum.
    for (field, charge, excess, native) in [
        ("service_tier", tokens(99_000), 94_000, 99_000),
        ("inference_geo", tokens(99_000), 94_000, 99_000),
        ("speed", tokens(99_000), 94_000, 99_000),
        ("server_tool_use", tokens(99_000), 94_000, 99_000),
        ("cache_creation", tokens(99_000), 94_000, 99_000),
        ("output_tokens_details", tokens(99_000), 94_000, 99_000),
        ("cache_read_input_tokens", bound, 0, 9_000),
        ("cache_creation_input_tokens", bound, 0, 9_000),
    ] {
        let mut body = reply(90_000, 9_000, 0);
        body["usage"][field] = Value::Null;
        cases.push((field, body, false, charge, excess, Some(native), None));
    }
    for (label, body, reliable, charge, excess, native, price) in cases {
        let usage = accounting::usage("anthropic", &body, false);
        let notes = accounting::reply_notes("anthropic", &body, false);
        let tariff = sample_price("anthropic");
        let found = (
            counts_reliable(&usage, &notes),
            observe_mcp_reply("anthropic", &body).await,
            native_budget_evidence(&usage, &notes)
                .accounted_units(RESERVED)
                .ok(),
            calculate(Some(&tariff), tariff.valid_from, &usage)
                .ok()
                .and_then(|c| c.micro_units),
        );
        println!("{label}: {found:?}");
        if found != (reliable, (charge, excess), native, price) {
            wrong.push(format!("{label}: {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A sum above the largest `BIGINT` never reaches the PostgreSQL daily budget, so
/// its reservation stays. MCP settlement stores the largest `BIGINT`.
#[tokio::test]
async fn a_sum_above_bigint_sends_no_daily_budget_settlement() {
    const LARGEST: u64 = i64::MAX as u64;
    for (output, sent) in [(0, true), (1, false)] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_secs(5))
            .connect_lazy(&format!(
                "postgres://test:test@{}/test?sslmode=disable",
                listener.local_addr().unwrap()
            ))
            .unwrap();
        // Every connection attempt is recorded and then closed.
        let (record, mut connected) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                let _ = record.send(());
            }
        });
        let (mut observer, _state, _context, mut recorded) =
            mcp_observer("anthropic", RESERVED, false).await;
        observer.budgets = Arc::new(munarium_store_pg::budget::PgBudgetStore::new(pool));
        observer.reservations = tokio::sync::Mutex::new(
            [(
                "attempt".to_string(),
                BudgetReservation {
                    id: "reservation".into(),
                    tenant: "tenant".into(),
                    config: "fixture".into(),
                    tier: "all".into(),
                    day: "2026-01-01".into(),
                    units: ESTIMATE,
                },
            )]
            .into(),
        );
        let usage = MoneyUsage {
            input: Some(LARGEST),
            output: Some(output),
            ..Default::default()
        };
        observer.finish("attempt", usage).await.unwrap();
        assert_eq!(connected.try_recv().is_ok(), sent, "LARGEST + {output}");
        assert_eq!(recorded.try_recv().unwrap().1, McpCharge::Tokens(LARGEST));
    }
}
