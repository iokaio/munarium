// SPDX-License-Identifier: Apache-2.0
//! What PostgreSQL stores when a model call settles, and what a later call is
//! told, up to the largest `BIGINT`.
//!
//! The tests return early when `MUNARIUM_TEST_DATABASE_URL` is unset, like the
//! other PostgreSQL tests of this crate. Usage is synthetic. Every accounting row
//! comes from the Server's own admission and settlement code, except where a test
//! says that it changes a row. Rows are read back over a separate connection.
use super::*;
use crate::mcp_generation::{
    admit_attempt, settle, Attempt, CallContext, GenerationPolicy, SharedPolicy, ACCOUNTING_PREFIX,
    ALLOWANCE_PREFIX,
};
use crate::providers_api::usage_tests::test_config;
use munarium_providers::accounting;
use serde_json::{json, Value};
use sqlx::postgres::{PgPool, PgPoolOptions};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The largest `BIGINT`.
const MAX: u64 = i64::MAX as u64;
/// MCP reservation and daily-budget estimate of a call made through the observer.
const BOUND: u64 = 5_000;
const ESTIMATE: u64 = 4_000;
/// Reservation of a call made directly through `admit_attempt`.
const SMALL: u64 = 100;
/// An ordinary allowance, far below `MAX`.
const ALLOWANCE: u64 = 1_000_000;
const ROUTE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Db {
    url: String,
    state: Arc<AppState>,
    pool: PgPool,
    reader: PgPool,
    tenant: String,
    day: String,
}

/// One MCP attempt with its violation row and daily scopes.
type Row = (
    String,
    String,
    String,
    Option<i64>,
    i64,
    i64,
    Option<i64>,
    Option<String>,
);

impl Db {
    /// `None` without a test database: the calling test did not run.
    async fn new() -> Option<Self> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("UNAVAILABLE: token limit tests require MUNARIUM_TEST_DATABASE_URL");
            return None;
        };
        let settings = crate::mcp::McpSettings {
            generation: GenerationPolicy::parse(r#"{"version":1}"#).unwrap(),
            ..Default::default()
        };
        let config = test_config(Some(url.clone()), crate::config::AuthMode::Disabled, false);
        let state = AppState::new_with_mcp(config, settings).await.unwrap();
        // This process is the only replica of its own environment.
        state.fleet.set_environment(&state.fleet.replica_id);
        let reader = PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();
        // Daily sums restart at midnight UTC. Do not start just before it.
        sqlx::query(
            "SELECT pg_sleep(CASE WHEN left_today < 60 THEN left_today + 1 ELSE 0 END)
               FROM (SELECT extract(epoch FROM date_trunc('day', now() AT TIME ZONE 'UTC')
                            + interval '1 day' - (now() AT TIME ZONE 'UTC'))::float8
                            AS left_today) t",
        )
        .execute(&reader)
        .await
        .unwrap();
        let day = sqlx::query_scalar("SELECT (now() AT TIME ZONE 'UTC')::date::text")
            .fetch_one(&reader)
            .await
            .unwrap();
        Some(Self {
            url,
            pool: state.pg_pool().unwrap().clone(),
            state,
            reader,
            tenant: format!("limit-{}", uuid::Uuid::new_v4().simple()),
            day,
        })
    }

    /// The same Server and database with a tenant that has no rows yet.
    fn new_tenant(&self) -> Self {
        Self {
            url: self.url.clone(),
            state: self.state.clone(),
            pool: self.pool.clone(),
            reader: self.reader.clone(),
            tenant: format!("limit-{}", uuid::Uuid::new_v4().simple()),
            day: self.day.clone(),
        }
    }

    /// Daily sums restart at midnight UTC, which would invalidate a result.
    async fn done(self) {
        let day: String = sqlx::query_scalar("SELECT (now() AT TIME ZONE 'UTC')::date::text")
            .fetch_one(&self.reader)
            .await
            .unwrap();
        assert_eq!(day, self.day, "the UTC day changed during the test; rerun");
    }

    fn context(&self, invocation: &str, ceiling: u64, daily: &[(&str, u64)]) -> CallContext {
        CallContext {
            tenant: self.tenant.clone(),
            invocation_id: invocation.into(),
            paid_enabled: true,
            policy: Ok(SharedPolicy {
                payer: "fictional".into(),
                request_ceiling: ceiling,
                daily: daily
                    .iter()
                    .map(|(id, allowance)| (("collection".to_string(), id.to_string()), *allowance))
                    .collect(),
            }),
            admitted: Default::default(),
            settlement_failed: Default::default(),
        }
    }

    async fn observer(
        &self,
        context: Arc<CallContext>,
        provider: &str,
        config: &str,
        limit: u64,
    ) -> Observer {
        crate::replica_fleet::beat(&self.state).await.unwrap();
        Observer {
            store: Some(MoneyStore(self.pool.clone())),
            budgets: self.state.budgets().clone(),
            config: config.into(),
            limit: Some(limit),
            reservations: Default::default(),
            admitted: Default::default(),
            tenant: self.tenant.clone(),
            invocation: context.invocation_id.clone(),
            provider: provider.into(),
            model: "fixture".into(),
            estimate: ESTIMATE,
            mcp: Some((
                context,
                BOUND,
                crate::replica_fleet::McpPolicyIdentity::new(
                    &self.state.fleet,
                    &self.state.mcp.settings.generation,
                ),
            )),
            mcp_attempts: Default::default(),
            pool: Some(self.pool.clone()),
            metrics: self.state.metrics.clone(),
        }
    }

    /// Every MCP attempt of the tenant.
    async fn ledger(&self) -> Vec<Row> {
        sqlx::query_as(
            "SELECT a.attempt_id, a.invocation_id, a.state, a.settled_units, a.bound_units,
                    a.request_ceiling, v.observed_units,
                    (SELECT string_agg(s.scope_id, ',' ORDER BY s.scope_id)
                       FROM mcp_token_attempt_scopes s WHERE s.attempt_id = a.attempt_id)
               FROM mcp_token_attempts a LEFT JOIN mcp_bound_violations v USING (attempt_id)
              WHERE a.tenant_id = $1 ORDER BY a.created_at, a.attempt_id",
        )
        .bind(&self.tenant)
        .fetch_all(&self.reader)
        .await
        .unwrap()
    }

    /// The exact MCP charge of an invocation and of a daily scope, without a cast.
    async fn charged(&self, invocation: &str, scope: &str) -> (String, String) {
        sqlx::query_as(
            "SELECT (SELECT COALESCE(sum(COALESCE(settled_units, bound_units)), 0)::text
                       FROM mcp_token_attempts WHERE tenant_id = $1 AND invocation_id = $2),
                    (SELECT COALESCE(sum(COALESCE(a.settled_units, a.bound_units)), 0)::text
                       FROM mcp_token_attempt_scopes s JOIN mcp_token_attempts a USING (attempt_id)
                      WHERE s.tenant_id = $1 AND s.scope_id = $3 AND s.day::text = $4)",
        )
        .bind(&self.tenant)
        .bind(invocation)
        .bind(scope)
        .bind(&self.day)
        .fetch_one(&self.reader)
        .await
        .unwrap()
    }

    /// One completed attempt in all three stores. Its invocation, daily scope and
    /// provider configuration all have the name `name`.
    async fn stored(&self, name: &str) -> Stored {
        let rows: Vec<Row> = self
            .ledger()
            .await
            .into_iter()
            .filter(|row| row.1 == name)
            .collect();
        assert_eq!(rows.len(), 1, "{name}: one MCP attempt");
        let (attempt, _, state, settled, bound, _, observed, _) = rows[0].clone();
        let open: bool = sqlx::query_scalar(
            "SELECT count(*) > 0 FROM mcp_bound_violations
              WHERE attempt_id = $1 AND cleared_at IS NULL",
        )
        .bind(&attempt)
        .fetch_one(&self.reader)
        .await
        .unwrap();
        assert_eq!(open, observed.is_some(), "{name}: a violation row is open");
        assert_eq!(bound, BOUND as i64, "{name}");

        let daily: Vec<(String, i64, Option<i64>, Option<Value>)> = sqlx::query_as(
            "SELECT state, units, original_units, usage_evidence -> 'source'
               FROM token_budget_reservations WHERE tenant_id = $1 AND config_name = $2",
        )
        .bind(&self.tenant)
        .bind(name)
        .fetch_all(&self.reader)
        .await
        .unwrap();
        assert_eq!(daily.len(), 1, "{name}: one daily-budget row");
        let (daily_state, units, original, source) = daily[0].clone();
        assert_eq!(original, Some(ESTIMATE as i64), "{name}");

        type Money = (String, Option<String>, Option<String>, Option<bool>);
        let money: Vec<Money> = sqlx::query_as(
            "SELECT a.accounted_units::text, o.observation ->> 'accounted_units',
                    o.calculation ->> 'micro_units', (o.observation ->> 'resolved')::boolean
               FROM monetary_attempts a LEFT JOIN monetary_observations o
                 ON o.tenant_id = a.tenant_id AND o.attempt_id = a.id
              WHERE a.tenant_id = $1 AND a.invocation_id = $2",
        )
        .bind(&self.tenant)
        .bind(name)
        .fetch_all(&self.reader)
        .await
        .unwrap();
        assert_eq!(money.len(), 1, "{name}: one monetary attempt");
        let (estimate, accounted, micro_units, resolved) = money[0].clone();
        assert_eq!(estimate, ESTIMATE.to_string(), "{name}");
        assert_eq!(resolved, accounted.as_ref().map(|_| true), "{name}");

        Stored {
            mcp: (state, settled),
            violation: observed,
            charged: self.charged(name, name).await,
            daily: (daily_state, units, source),
            money: accounted.map(|units| (units, micro_units)),
        }
    }
}

/// What a completed attempt left in the database.
#[derive(Debug, Clone, PartialEq)]
struct Stored {
    /// State and settled units.
    mcp: (String, Option<i64>),
    /// Observed units of the violation row.
    violation: Option<i64>,
    /// Exact MCP charge of the invocation and of the daily scope.
    charged: (String, String),
    /// State, units and usage source of the daily provider budget.
    daily: (String, i64, Option<Value>),
    /// Accounted units and price of the monetary observation.
    money: Option<(String, Option<String>)>,
}

/// The fields that differ. All settlement comparisons use this.
fn differences(expected: &Stored, found: &Stored) -> Vec<String> {
    let mut out = Vec::new();
    if expected.mcp != found.mcp {
        out.push(format!("mcp {:?}, not {:?}", found.mcp, expected.mcp));
    }
    if expected.violation != found.violation {
        out.push(format!(
            "violation {:?}, not {:?}",
            found.violation, expected.violation
        ));
    }
    if expected.charged != found.charged {
        out.push(format!(
            "charged {:?}, not {:?}",
            found.charged, expected.charged
        ));
    }
    if expected.daily != found.daily {
        out.push(format!("daily {:?}, not {:?}", found.daily, expected.daily));
    }
    if expected.money != found.money {
        out.push(format!("money {:?}, not {:?}", found.money, expected.money));
    }
    out
}

/// `mcp` is the settled value, or `None` for an uncertain attempt. `daily` is the
/// settled value and its source, or `None` for a reservation that stays held.
fn expect(
    mcp: Option<u64>,
    violation: Option<u64>,
    daily: Option<(u64, UsageSource)>,
    money: Option<(u64, Option<u64>)>,
) -> Stored {
    let charge = mcp.unwrap_or(BOUND).to_string();
    Stored {
        mcp: match mcp {
            Some(units) => ("settled".into(), Some(units as i64)),
            None => ("uncertain".into(), None),
        },
        violation: violation.map(|units| units as i64),
        charged: (charge.clone(), charge),
        daily: match daily {
            Some((units, source)) => (
                "settled".into(),
                units as i64,
                Some(serde_json::to_value(source).unwrap()),
            ),
            None => ("held".into(), ESTIMATE as i64, None),
        },
        money: money.map(|(units, price)| (units.to_string(), price.map(|p| p.to_string()))),
    }
}

/// The category of an admission. Anything else is a failure of the test.
fn category(result: &Result<Attempt>) -> &'static str {
    match result {
        Ok(_) => "admitted",
        Err(KernelError::RateLimited(m)) if m.starts_with(ALLOWANCE_PREFIX) => "allowance",
        Err(KernelError::Storage(m)) if m.starts_with(ACCOUNTING_PREFIX) => "accounting",
        Err(other) => panic!("unexpected refusal: {other:?}"),
    }
}

async fn admit(pool: &PgPool, context: &CallContext) -> Result<Attempt> {
    admit_attempt(Some(pool), context, "fixture", "fixture", SMALL).await
}

/// Admit one attempt per amount while all reservations still fit, then settle
/// them in order. `None` is an attempt without usable counts.
async fn admit_then_settle(db: &Db, calls: &[(&CallContext, Option<u64>)]) {
    let mut attempts = Vec::new();
    for (context, _) in calls {
        attempts.push(admit(&db.pool, context).await.unwrap());
    }
    for (attempt, (_, amount)) in attempts.iter().zip(calls) {
        let (changed, _) = settle(Some(&db.pool), attempt, *amount).await.unwrap();
        assert!(changed);
    }
}

fn anthropic(input: u64, output: u64) -> Value {
    json!({"usage": {"input_tokens": input, "output_tokens": output}})
}

/// An OpenAI reply whose total contradicts its counts.
fn wrong_total(input: u64, output: u64) -> Value {
    json!({"usage": {"prompt_tokens": input, "completion_tokens": output, "total_tokens": 1}})
}

fn with_search(input: u64, output: u64) -> Value {
    let mut body = anthropic(input, output);
    body["usage"]["server_tool_use"] = json!({"web_search_requests": 1, "web_fetch_requests": 0});
    body
}

/// One micro-unit per token.
async fn add_prices(db: &Db) {
    for provider in ["anthropic", "openai"] {
        let price: PriceSnapshot = serde_json::from_value(json!({
            "id": format!("fictional-{provider}"), "provider": provider, "route": ROUTE,
            "model": "fixture", "currency": "USD", "basis": "inclusive",
            "valid_from": "2020-01-01T00:00:00Z", "valid_until": "2090-01-01T00:00:00Z",
            "rates": {
                "input": {"micro_units": 1, "per_tokens": 1},
                "output": {"micro_units": 1, "per_tokens": 1}
            }
        }))
        .unwrap();
        MoneyStore(db.pool.clone())
            .add_price(&db.tenant, &price)
            .await
            .unwrap();
    }
}

/// Reserve and settle one reply through the observer, as a provider adapter does.
async fn complete(db: &Db, name: &str, provider: &str, body: &Value) -> Arc<CallContext> {
    let context = Arc::new(db.context(name, ALLOWANCE, &[(name, ALLOWANCE)]));
    let observer = db
        .observer(context.clone(), provider, name, ALLOWANCE)
        .await;
    let attempt = observer.begin(ROUTE).await.unwrap();
    observer
        .finish_with_notes(
            &attempt,
            accounting::usage(provider, body, false),
            &accounting::reply_notes(provider, body, false),
        )
        .await
        .unwrap();
    context
}

#[tokio::test]
async fn settlement_rows_and_the_next_call() {
    use UsageSource::{Malformed, Missing, ProviderReported};
    let Some(db) = Db::new().await else { return };
    add_prices(&db).await;
    let mut priority = anthropic(40, 14);
    priority["usage"]["service_tier"] = json!("priority");
    const HALF: u64 = MAX + 1;

    // Name, provider, reply, stored rows, next MCP call, next daily reservation.
    let cases = [
        (
            "reliable",
            "anthropic",
            anthropic(40, 14),
            expect(
                Some(54),
                None,
                Some((54, ProviderReported)),
                Some((54, Some(54))),
            ),
            ("admitted", "granted"),
        ),
        (
            "price unknown",
            "anthropic",
            priority,
            expect(
                Some(54),
                None,
                Some((54, ProviderReported)),
                Some((ESTIMATE, None)),
            ),
            ("admitted", "granted"),
        ),
        (
            "unreliable below the reservation",
            "openai",
            wrong_total(40, 14),
            expect(
                None,
                None,
                Some((ESTIMATE, Malformed)),
                Some((ESTIMATE, None)),
            ),
            ("admitted", "granted"),
        ),
        (
            "unreliable at the reservation",
            "openai",
            wrong_total(4_000, 1_000),
            expect(None, None, Some((BOUND, Malformed)), Some((BOUND, None))),
            ("admitted", "granted"),
        ),
        (
            "unreliable above the reservation",
            "openai",
            wrong_total(90_000, 9_000),
            expect(
                Some(99_000),
                Some(99_000),
                Some((99_000, Malformed)),
                Some((99_000, None)),
            ),
            ("admitted", "granted"),
        ),
        (
            "tool count below the reservation",
            "anthropic",
            with_search(40, 14),
            expect(
                None,
                None,
                Some((ESTIMATE, Malformed)),
                Some((ESTIMATE, None)),
            ),
            ("admitted", "granted"),
        ),
        (
            "tool count above the reservation",
            "anthropic",
            with_search(90_000, 9_000),
            expect(
                Some(99_000),
                Some(99_000),
                Some((99_000, Malformed)),
                Some((99_000, None)),
            ),
            ("admitted", "granted"),
        ),
        (
            "input missing",
            "anthropic",
            json!({"usage": {"output_tokens": 9_000}}),
            expect(None, None, Some((9_000, Malformed)), Some((9_000, None))),
            ("admitted", "granted"),
        ),
        (
            "both missing",
            "openai",
            json!({}),
            expect(
                None,
                None,
                Some((ESTIMATE, Missing)),
                Some((ESTIMATE, None)),
            ),
            ("admitted", "granted"),
        ),
        (
            "sum above u64",
            "anthropic",
            anthropic(u64::MAX, 1),
            expect(None, None, None, None),
            ("admitted", "granted"),
        ),
        (
            "largest BIGINT",
            "anthropic",
            anthropic(MAX, 0),
            expect(
                Some(MAX),
                Some(MAX),
                Some((MAX, ProviderReported)),
                Some((MAX, Some(MAX))),
            ),
            ("allowance", "exhausted"),
        ),
        (
            "one above BIGINT",
            "anthropic",
            anthropic(MAX, 1),
            expect(Some(MAX), Some(MAX), None, Some((HALF, Some(HALF)))),
            ("allowance", "granted"),
        ),
        (
            "one above BIGINT, unreliable",
            "openai",
            wrong_total(MAX, 1),
            expect(Some(MAX), Some(MAX), None, Some((HALF, None))),
            ("allowance", "granted"),
        ),
        (
            "largest u64",
            "anthropic",
            anthropic(u64::MAX, 0),
            expect(Some(MAX), Some(MAX), None, Some((u64::MAX, Some(u64::MAX)))),
            ("allowance", "granted"),
        ),
    ];

    let mut wrong = Vec::new();
    for (name, provider, body, expected, next) in cases {
        let metric = "munarium_mcp_generation_excess_tokens_total";
        let before = db.state.metrics.counter_sum(metric, "");
        let context = complete(&db, name, provider, &body).await;
        let excess = db
            .state
            .metrics
            .counter_sum(metric, "")
            .wrapping_sub(before);
        let found = db.stored(name).await;
        for difference in differences(&expected, &found) {
            wrong.push(format!("{name}: {difference}"));
        }
        let expected_excess = expected.violation.map_or(0, |units| units as u64 - BOUND);
        if excess != expected_excess {
            wrong.push(format!("{name}: excess {excess}, not {expected_excess}"));
        }

        let mcp = category(&admit(&db.pool, &context).await);
        if mcp != "admitted" && db.stored(name).await != found {
            wrong.push(format!("{name}: the refusal changed a row"));
        }
        let estimate = BudgetEstimate {
            units: SMALL,
            revision: None,
        };
        let daily = match db
            .state
            .budgets()
            .reserve_estimated(&db.tenant, name, "all", estimate, Some(ALLOWANCE))
            .await
            .unwrap()
        {
            BudgetOutcome::Granted(_) => "granted",
            BudgetOutcome::Exhausted { .. } => "exhausted",
            BudgetOutcome::Unlimited => "unlimited",
        };
        if (mcp, daily) != next {
            wrong.push(format!("{name}: next {:?}, not {next:?}", (mcp, daily)));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    db.done().await;
}

type Sequence = (&'static str, &'static [Option<u64>], &'static str);

/// Amounts settled in one scope, and their exact sum. `None` keeps its reservation
/// of 100. The next call is refused as exhausted after each of them.
const SEQUENCES: [Sequence; 6] = [
    ("largest only", &[Some(MAX)], "9223372036854775807"),
    (
        "sum is MAX",
        &[Some(MAX - 54), Some(54)],
        "9223372036854775807",
    ),
    (
        "sum is MAX + 1",
        &[Some(MAX - 53), Some(54)],
        "9223372036854775808",
    ),
    (
        "small, then largest",
        &[Some(54), Some(MAX)],
        "9223372036854775861",
    ),
    (
        "uncertain, then largest",
        &[None, Some(MAX)],
        "9223372036854775907",
    ),
    (
        "above u64",
        &[Some(MAX), Some(MAX), Some(MAX)],
        "27670116110564327421",
    ),
];

/// Refuse one call from each of two connections and show that no row changed.
/// `context` makes a new call each time, so nothing in memory is carried over.
async fn refused_twice(
    db: &Db,
    single: &PgPool,
    context: impl Fn() -> CallContext,
) -> &'static str {
    let before = db.ledger().await;
    let first = category(&admit(single, &context()).await);
    // A second connection would wait here if the first call kept its locks.
    let second = category(&admit(&db.pool, &context()).await);
    assert_eq!(first, second);
    assert_eq!(db.ledger().await, before, "a refused call changed a row");
    first
}

async fn single_connection(db: &Db) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(&db.url)
        .await
        .unwrap()
}

/// One invocation. It has no daily scope here, so only the request sum is read.
#[tokio::test]
async fn request_scope_after_large_settlements() {
    let Some(server) = Db::new().await else {
        return;
    };
    for (name, amounts, sum) in SEQUENCES {
        let db = server.new_tenant();
        let single = single_connection(&db).await;
        let call = || db.context("call", ALLOWANCE, &[]);
        let context = call();
        let calls: Vec<_> = amounts.iter().map(|amount| (&context, *amount)).collect();
        admit_then_settle(&db, &calls).await;
        assert_eq!(db.charged("call", "").await.0, sum, "{name}");
        assert_eq!(
            refused_twice(&db, &single, call).await,
            "allowance",
            "{name}"
        );

        // The spend stays readable. A total that does not fit has its exact text.
        let settled: u128 = amounts.iter().flatten().map(|n| u128::from(*n)).sum();
        let mut expected = json!({
            "attempts": amounts.len(),
            "outstanding_reserved_tokens": if amounts.contains(&None) { SMALL } else { 0 },
            "settled_tokens": settled.min(u128::from(MAX)) as i64,
        });
        if settled > u128::from(MAX) {
            expected["settled_tokens_exact"] = json!(settled.to_string());
        }
        let spend = crate::mcp_store::spend(&db.state, &db.tenant, "call")
            .await
            .unwrap();
        assert_eq!(spend, expected, "{name}");

        let other = db.context("other call", ALLOWANCE, &[]);
        assert_eq!(
            category(&admit(&single, &other).await),
            "admitted",
            "{name}"
        );
        db.done().await;
    }
}

/// One daily scope, used by separate invocations. The next call is new, so its
/// request sum is zero.
#[tokio::test]
async fn daily_scope_after_large_settlements() {
    let Some(server) = Db::new().await else {
        return;
    };
    for (name, amounts, sum) in SEQUENCES {
        let db = server.new_tenant();
        let single = single_connection(&db).await;
        let contexts: Vec<_> = (0..amounts.len())
            .map(|i| db.context(&format!("call {i}"), ALLOWANCE, &[("shared", ALLOWANCE)]))
            .collect();
        let calls: Vec<_> = contexts.iter().zip(amounts.iter().copied()).collect();
        admit_then_settle(&db, &calls).await;

        let next = || db.context("next call", ALLOWANCE, &[("shared", ALLOWANCE)]);
        let charged = db.charged("next call", "shared").await;
        assert_eq!(charged, ("0".into(), sum.into()), "{name}");
        assert_eq!(
            refused_twice(&db, &single, next).await,
            "allowance",
            "{name}"
        );
        // A call that also uses an unaffected scope reserves nothing in either.
        let both = || {
            db.context(
                "next call",
                ALLOWANCE,
                &[("shared", ALLOWANCE), ("another", ALLOWANCE)],
            )
        };
        assert_eq!(
            refused_twice(&db, &single, both).await,
            "allowance",
            "{name}"
        );
        assert_eq!(db.charged("next call", "another").await.1, "0", "{name}");

        // Another scope, and the same scope name in another tenant, still admit.
        let another = db.context("next call", ALLOWANCE, &[("another", ALLOWANCE)]);
        assert_eq!(category(&admit(&single, &another).await), "admitted");
        let mut tenant = next();
        tenant.tenant = format!("{}-other", db.tenant);
        assert_eq!(category(&admit(&single, &tenant).await), "admitted");
        db.done().await;
    }
}

/// The request and daily sums are above their limits in the same call. The request
/// sum is read first, and its message says that nothing is left.
#[tokio::test]
async fn both_scopes_after_large_settlements() {
    let Some(server) = Db::new().await else {
        return;
    };
    for (name, amounts, sum) in SEQUENCES {
        let db = server.new_tenant();
        let single = single_connection(&db).await;
        let call = || db.context("call", ALLOWANCE, &[("shared", ALLOWANCE)]);
        let context = call();
        let calls: Vec<_> = amounts.iter().map(|amount| (&context, *amount)).collect();
        admit_then_settle(&db, &calls).await;
        let charged = db.charged("call", "shared").await;
        assert_eq!(charged, (sum.into(), sum.into()), "{name}");
        assert_eq!(
            refused_twice(&db, &single, call).await,
            "allowance",
            "{name}"
        );
        let refusal = admit(&db.pool, &call()).await.unwrap_err().to_string();
        assert!(
            refusal.contains("this request has 0 of 1000000 tokens left"),
            "{name}: {refusal}"
        );
        db.done().await;
    }
}

/// The largest allowance that can be configured, with a sum on each side of it.
/// `room` is what is left for the next reservation.
#[tokio::test]
async fn the_largest_allowance_admits_up_to_exactly_that_amount() {
    let Some(server) = Db::new().await else {
        return;
    };
    for daily in [false, true] {
        for (settled, room) in [(MAX - SMALL, SMALL), (MAX - SMALL + 1, SMALL - 1), (MAX, 0)] {
            let db = server.new_tenant();
            let context = |invocation: &str| {
                if daily {
                    db.context(invocation, MAX, &[("shared", MAX)])
                } else {
                    db.context(invocation, MAX, &[])
                }
            };
            let first = context("first");
            admit_then_settle(&db, &[(&first, Some(settled))]).await;
            let next = context(if daily { "next" } else { "first" });
            let result = admit(&db.pool, &next).await;
            let expected = if room >= SMALL {
                "admitted"
            } else {
                "allowance"
            };
            assert_eq!(category(&result), expected, "daily {daily}, {settled}");
            if result.is_ok() {
                assert_eq!(category(&admit(&db.pool, &next).await), "allowance");
            }
            assert!(db.ledger().await.iter().all(|row| row.5 == i64::MAX));
            db.done().await;
        }
    }
}

/// `docs/api/errors.md` gives `mcp-allowance-exhausted` to a call that does not fit
/// the request or daily allowance, also when the spend no longer fits `BIGINT`.
#[tokio::test]
async fn documented_refusal_category() {
    let Some(db) = Db::new().await else { return };
    let request = db.context("request", ALLOWANCE, &[]);
    admit_then_settle(&db, &[(&request, Some(54)), (&request, Some(MAX))]).await;
    let first = db.context("first", ALLOWANCE, &[("shared", ALLOWANCE)]);
    let second = db.context("second", ALLOWANCE, &[("shared", ALLOWANCE)]);
    admit_then_settle(&db, &[(&first, Some(54)), (&second, Some(MAX))]).await;
    let next = db.context("next", ALLOWANCE, &[("shared", ALLOWANCE)]);

    let mut wrong = Vec::new();
    for (scope, context) in [("request", &request), ("daily", &next)] {
        let refusal = admit(&db.pool, context).await.unwrap_err();
        let slug = crate::error::problem_slug(&refusal);
        if slug != "mcp-allowance-exhausted" {
            wrong.push(format!("{scope}: {slug}"));
        }
    }
    db.done().await;
    assert!(
        wrong.is_empty(),
        "documented mcp-allowance-exhausted, observed {}",
        wrong.join(", ")
    );
}

/// `GenerationPolicy::parse` refuses allowances above `MAX`. If one reaches admission
/// anyway, it acts as `MAX`, and the stored ceiling is the one that was enforced.
#[tokio::test]
async fn an_allowance_above_the_limit_acts_as_the_limit() {
    let Some(db) = Db::new().await else { return };
    let context = db.context("call", u64::MAX, &[("shared", u64::MAX)]);
    admit_then_settle(&db, &[(&context, Some(MAX - SMALL))]).await;
    assert_eq!(category(&admit(&db.pool, &context).await), "admitted");
    assert_eq!(category(&admit(&db.pool, &context).await), "allowance");
    let next = db.context("next", u64::MAX, &[("shared", u64::MAX)]);
    assert_eq!(category(&admit(&db.pool, &next).await), "allowance");
    let rows = db.ledger().await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.5 == i64::MAX), "{rows:?}");
    db.done().await;
}

/// The daily provider budget treats a sum above `MAX` as exhausted, and its report
/// stays readable. MCP admission comes first and its reservation is released.
#[tokio::test]
async fn daily_provider_budget_after_large_settlements() {
    let Some(db) = Db::new().await else { return };
    for (config, amounts) in [
        ("largest only", vec![MAX]),
        ("small, then largest", vec![54, MAX]),
        ("above u64", vec![MAX, MAX, MAX]),
    ] {
        let mut open = Vec::new();
        for i in 0..amounts.len() {
            let name = format!("{config} {i}");
            let context = Arc::new(db.context(&name, ALLOWANCE, &[(&name, ALLOWANCE)]));
            let observer = db.observer(context, "anthropic", config, ALLOWANCE).await;
            let attempt = observer.begin(ROUTE).await.unwrap();
            open.push((observer, attempt));
        }
        for ((observer, attempt), units) in open.iter().zip(&amounts) {
            let usage = MoneyUsage {
                input: Some(*units),
                output: Some(0),
                ..Default::default()
            };
            observer.finish(attempt, usage).await.unwrap();
        }
        let budget = || async {
            sqlx::query_as::<_, (String, String, i64)>(
                "SELECT id, state, units FROM token_budget_reservations
                  WHERE tenant_id = $1 AND config_name = $2 ORDER BY id",
            )
            .bind(&db.tenant)
            .bind(config)
            .fetch_all(&db.reader)
            .await
            .unwrap()
        };
        let before = budget().await;
        let mut stored: Vec<_> = before.iter().map(|row| (row.1.as_str(), row.2)).collect();
        stored.sort_unstable();
        let mut settled: Vec<_> = amounts.iter().map(|u| ("settled", *u as i64)).collect();
        settled.sort_unstable();
        assert_eq!(stored, settled, "{config}");

        let name = format!("{config} next");
        let context = Arc::new(db.context(&name, ALLOWANCE, &[(&name, ALLOWANCE)]));
        let observer = db.observer(context, "anthropic", config, ALLOWANCE).await;
        let refusal = observer.begin(ROUTE).await.unwrap_err();
        assert_eq!(
            crate::error::problem_slug(&refusal),
            "daily-cap-reached",
            "{config}: {refusal}"
        );
        assert_eq!(budget().await, before, "{config}: the budget rows changed");
        let released: Vec<_> = db
            .ledger()
            .await
            .into_iter()
            .filter(|row| row.1 == name)
            .map(|row| (row.2, row.3))
            .collect();
        assert_eq!(released, [("released".to_string(), Some(0))], "{config}");
        let money: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM monetary_attempts WHERE tenant_id = $1 AND invocation_id = $2",
        )
        .bind(&db.tenant)
        .bind(&name)
        .fetch_one(&db.reader)
        .await
        .unwrap();
        assert_eq!(money, 0, "{config}: a refused call has no monetary attempt");
    }
    // The tenant's report for the day is readable, with the exact totals.
    let report = crate::reports_api::op_budgets(&db.state, &db.tenant)
        .await
        .unwrap();
    let report = serde_json::to_value(report).unwrap();
    let row = |config: &str, reservations: u64, exact: Option<&str>| {
        let mut row = json!({
            "config": config, "tier": "all", "day": db.day, "held_tokens": 0,
            "settled_tokens": i64::MAX, "reservations": reservations,
        });
        if let Some(exact) = exact {
            row["settled_tokens_exact"] = json!(exact);
        }
        row
    };
    assert_eq!(
        report,
        json!([
            row("above u64", 3, Some("27670116110564327421")),
            row("largest only", 1, None),
            row("small, then largest", 2, Some("9223372036854775861")),
        ])
    );
    // Another configuration of the same tenant is unaffected.
    let context = Arc::new(db.context("other", ALLOWANCE, &[("other", ALLOWANCE)]));
    let observer = db.observer(context, "anthropic", "other", ALLOWANCE).await;
    observer.begin(ROUTE).await.unwrap();
    db.done().await;
}

/// The settlement of a call can fail after its reservation is stored. The test
/// causes that by giving the observer a closed pool.
#[tokio::test]
async fn a_failed_settlement_keeps_the_reservation() {
    let Some(db) = Db::new().await else { return };
    let allowance = BOUND + SMALL - 1;
    let context = Arc::new(db.context("call", ALLOWANCE, &[("shared", allowance)]));
    let mut observer = db
        .observer(context.clone(), "anthropic", "fixture", ALLOWANCE)
        .await;
    let attempt = observer.begin(ROUTE).await.unwrap();
    let closed = single_connection(&db).await;
    closed.close().await;
    observer.pool = Some(closed);
    let usage = accounting::usage("anthropic", &anthropic(MAX, 0), false);
    observer.finish(&attempt, usage).await.unwrap();

    let rows = db.ledger().await;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].2.as_str(), rows[0].3), ("reserved", None));
    assert_eq!(rows[0].6, None, "no violation row");
    // The same call stops. Another call counts the reservation.
    assert_eq!(category(&admit(&db.pool, &context).await), "accounting");
    let other = db.context("other", ALLOWANCE, &[("shared", allowance)]);
    assert_eq!(category(&admit(&db.pool, &other).await), "allowance");
    let roomier = db.context("other", ALLOWANCE, &[("shared", allowance + 1)]);
    assert_eq!(category(&admit(&db.pool, &roomier).await), "admitted");
    db.done().await;
}

/// A violation row stays visible but stops nothing by itself. The adjusted balances
/// decide, so later calls are admitted while they fit their allowances. The comment
/// in migration 0070 that says otherwise is superseded.
#[tokio::test]
async fn an_open_violation_does_not_block_later_calls() {
    let Some(db) = Db::new().await else { return };
    let context = complete(&db, "call", "anthropic", &anthropic(90_000, 9_000)).await;
    assert_eq!(db.stored("call").await.violation, Some(99_000));
    let observer = db.observer(context, "anthropic", "call", ALLOWANCE).await;
    observer.begin(ROUTE).await.unwrap();
    let context = Arc::new(db.context("another call", ALLOWANCE, &[("call", ALLOWANCE)]));
    let observer = db.observer(context, "anthropic", "call", ALLOWANCE).await;
    observer.begin(ROUTE).await.unwrap();

    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_bound_violations
          WHERE tenant_id = $1 AND provider_config = 'call' AND model = 'fixture'
            AND cleared_at IS NULL",
    )
    .bind(&db.tenant)
    .fetch_one(&db.reader)
    .await
    .unwrap();
    let rows = db.ledger().await;
    assert_eq!((open, rows.len()), (1, 3));
    db.done().await;
}

struct Abort(tokio::task::JoinHandle<()>);
impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The whole path from the gateway to the stored rows, with a loopback provider.
#[tokio::test]
async fn gateway_call_after_a_large_reply() {
    let Some(db) = Db::new().await else { return };
    crate::replica_fleet::beat(&db.state).await.unwrap();
    let arrivals = Arc::new(AtomicUsize::new(0));
    let seen = arrivals.clone();
    // The first reply reports 54 tokens, the second the largest BIGINT.
    let app = axum::Router::new().route(
        "/api/chat",
        axum::routing::post(move || {
            let (input, output) = [(40, 14), (MAX, 0)][seen.fetch_add(1, Ordering::SeqCst).min(1)];
            async move {
                Json(json!({
                    "done": true, "done_reason": "stop",
                    "message": {"role": "assistant", "content": "ok"},
                    "prompt_eval_count": input, "eval_count": output
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let _server = Abort(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap()
    }));
    let yaml = format!("apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: fixture}}\nspec:\n  provider: ollama\n  endpoint: {endpoint}\n  models: {{fast: fixture}}\n");
    let state = &db.state;
    state.providers.apply(&db.tenant, &yaml).await.unwrap();
    let store = state.store_for(&db.tenant).await.unwrap();
    let call = |context: Arc<CallContext>| {
        crate::mcp_generation::scope(
            context,
            crate::providers_api::op_complete(
                &state.provider_calls,
                &db.tenant,
                store.as_ref(),
                "fixture",
                munarium_api_types::CompleteRequest {
                    tier: Some("fast".into()),
                    prompt: Some("test".into()),
                    max_tokens: Some(16),
                    ..Default::default()
                },
            ),
        )
    };
    let context = Arc::new(db.context("call", ALLOWANCE, &[("shared", ALLOWANCE)]));
    call(context.clone()).await.unwrap();
    call(context.clone()).await.unwrap();
    let rows = db.ledger().await;
    let settled: Vec<_> = rows.iter().map(|row| (row.2.as_str(), row.3)).collect();
    assert_eq!(
        settled,
        [("settled", Some(54)), ("settled", Some(i64::MAX))]
    );

    // The same invocation, then a new one in the same daily scope.
    let new = Arc::new(db.context("new call", ALLOWANCE, &[("shared", ALLOWANCE)]));
    for context in [context, new] {
        let refusal = call(context).await.unwrap_err();
        assert_eq!(
            crate::error::problem_slug(&refusal),
            "mcp-allowance-exhausted"
        );
    }
    assert_eq!(
        arrivals.load(Ordering::SeqCst),
        2,
        "refused calls sent nothing"
    );
    assert_eq!(db.ledger().await, rows);
    db.done().await;
}

/// Shows that the comparisons used above notice a wrong value. The `UPDATE`
/// statements stand for a wrong stored result.
#[tokio::test]
async fn control_wrong_values_are_noticed() {
    let Some(db) = Db::new().await else { return };
    complete(&db, "call", "openai", &wrong_total(90_000, 9_000)).await;
    let expected = expect(
        Some(99_000),
        Some(99_000),
        Some((99_000, UsageSource::Malformed)),
        Some((99_000, None)),
    );
    let found = db.stored("call").await;
    assert_eq!(differences(&expected, &found), Vec::<String>::new());

    // Wrong queried values, one field at a time.
    let mut altered = vec![found.clone(); 5];
    altered[0].mcp.1 = Some(98_999);
    altered[1].violation = None;
    altered[2].charged.1 = "5000".into();
    altered[3].daily.1 = ESTIMATE as i64;
    altered[4].money = None;
    for value in &altered {
        assert_eq!(differences(&expected, value).len(), 1, "{value:?}");
    }

    // A wrong stored value.
    let changed = sqlx::query(
        "UPDATE mcp_token_attempts SET settled_units = 98999
          WHERE tenant_id = $1 AND invocation_id = 'call'",
    )
    .bind(&db.tenant)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    let noticed = differences(&expected, &db.stored("call").await);
    assert_eq!(noticed.len(), 2, "the attempt and its sums: {noticed:?}");

    db.done().await;
}

/// A read that really fails is still unavailable accounting, for either sum, and
/// reserves nothing. A temporary table with the same name and no usable columns
/// hides the real one on this test's own connection.
#[tokio::test]
async fn a_failed_read_is_unavailable_accounting() {
    let Some(db) = Db::new().await else { return };
    let call = || db.context("call", ALLOWANCE, &[("shared", ALLOWANCE)]);
    admit_then_settle(&db, &[(&call(), Some(54))]).await;
    let before = db.ledger().await;
    for table in ["mcp_token_attempts", "mcp_token_attempt_scopes"] {
        let single = single_connection(&db).await;
        assert_eq!(category(&admit(&single, &call()).await), "admitted");
        let before_failure = db.ledger().await;
        sqlx::query(&format!("CREATE TEMPORARY TABLE {table} (unusable int)"))
            .execute(&single)
            .await
            .unwrap();
        let logs = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::WARN)
            .with_writer(std::sync::Arc::new(logs.reopen().unwrap()))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        assert_eq!(
            category(&admit(&single, &call()).await),
            "accounting",
            "{table}"
        );
        let text = std::fs::read_to_string(logs.path()).unwrap();
        assert!(
            text.lines().any(|line| {
                let event: serde_json::Value = serde_json::from_str(line).unwrap();
                event["fields"]["message"] == "MCP generation accounting failed"
                    && event["fields"]["error"] == "PostgreSQL error (SQLSTATE 42703)"
            }),
            "expected undefined_column SQLSTATE on the accounting warning"
        );
        assert!(!text.contains("SELECT") && !text.contains(&db.tenant));
        assert_eq!(db.ledger().await, before_failure, "{table}");
    }
    assert_eq!(db.ledger().await.len(), before.len() + 2);
    db.done().await;
}

/// Applying a provider ceiling above `MAX` is refused, but a configuration that an
/// earlier version stored keeps working. Its ceiling acts as `MAX`, and the report
/// shows the ceiling that is enforced.
#[tokio::test]
async fn a_stored_provider_ceiling_above_the_limit_acts_as_the_limit() {
    let Some(db) = Db::new().await else { return };
    let yaml = format!("apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: earlier}}\nspec:\n  provider: ollama\n  endpoint: http://127.0.0.1:1\n  models: {{fast: fixture}}\n  budgets:\n    dailyTokens: {{fast: {}}}\n", u64::MAX);
    sqlx::query("INSERT INTO provider_configs (tenant_id, name, yaml) VALUES ($1, 'earlier', $2)")
        .bind(&db.tenant)
        .bind(&yaml)
        .execute(&db.pool)
        .await
        .unwrap();
    let state = &db.state;
    state.providers.get(&db.tenant, "earlier").await.unwrap();
    let report = || async {
        let rows = crate::reports_api::op_budgets(state, &db.tenant)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        (rows[0].limit, rows[0].remaining)
    };
    assert_eq!(report().await, (Some(i64::MAX), Some(i64::MAX)));
    let budgets = state.budgets();
    let BudgetOutcome::Granted(first) = budgets
        .reserve(&db.tenant, "earlier", "fast", SMALL, Some(u64::MAX))
        .await
        .unwrap()
    else {
        panic!("the first reservation fits")
    };
    budgets.settle(&first, Some(MAX - 1)).await.unwrap();
    assert_eq!(report().await, (Some(i64::MAX), Some(1)));
    let next = budgets
        .reserve(&db.tenant, "earlier", "fast", 2, Some(u64::MAX))
        .await
        .unwrap();
    assert_eq!(
        next,
        BudgetOutcome::Exhausted {
            requested: 2,
            remaining: 1,
            limit: MAX
        }
    );
    db.done().await;
}
