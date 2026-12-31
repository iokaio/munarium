// SPDX-License-Identifier: Apache-2.0
//! Optional async observer at the actual HTTP retry boundary. Task-local scope
//! binds a tenant invocation without changing the legacy ModelProvider trait.
use munarium_core::money::MoneyUsage;
use munarium_core::{KernelError, Result};
use serde_json::Value;
use std::sync::Arc;

#[async_trait::async_trait]
pub trait AttemptObserver: Send + Sync {
    async fn begin(&self, route: &str) -> Result<String>;
    async fn finish(&self, attempt: &str, usage: MoneyUsage) -> Result<()>;
    /// Usage and fixed notes on the reply, delivered together at completion.
    /// The default calls `finish`, so existing observers are unchanged.
    async fn finish_with_notes(
        &self,
        attempt: &str,
        usage: MoneyUsage,
        _notes: &[ReplyNote],
    ) -> Result<()> {
        self.finish(attempt, usage).await
    }
    /// The model named in the reply, reported after `finish_with_notes`. The
    /// value is untrusted provider text: observers must not log or store it
    /// without comparing it against an expected model identifier. The default
    /// ignores it, so existing observers are unchanged.
    async fn reply_model(&self, _attempt: &str, _model: &str) -> Result<()> {
        Ok(())
    }
}

pub struct Context {
    pub observer: Arc<dyn AttemptObserver>,
    pub routing: Option<String>,
    current: tokio::sync::Mutex<Option<String>>,
}

impl Context {
    pub fn new(observer: Arc<dyn AttemptObserver>, routing: Option<String>) -> Self {
        Self {
            observer,
            routing,
            current: tokio::sync::Mutex::new(None),
        }
    }
}

tokio::task_local! { pub static CONTEXT: Context; }

pub(crate) async fn begin(url: &str) -> Result<()> {
    let Some((observer, routing)) = CONTEXT
        .try_with(|c| (c.observer.clone(), c.routing.clone()))
        .ok()
    else {
        return Ok(());
    };
    let route =
        route_identity(url, routing.as_deref()).unwrap_or_else(|| "unpriceable-route".into());
    let id = observer.begin(&route).await?;
    CONTEXT
        .with(|c| c.current.try_lock().map(|mut current| *current = Some(id)))
        .map_err(|_| KernelError::Provider("concurrent accounting attempt".into()))?;
    Ok(())
}

/// Hash an effective route only when its URL carries no userinfo or arbitrary
/// query values that could be credentials. Unknown routes cannot match a tariff.
pub fn route_identity(url: &str, routing: Option<&str>) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || parsed.query_pairs().any(|(key, _)| key != "api-version")
    {
        return None;
    }
    // Sorted insertion also survives serde_json/preserve_order unification.
    let parts = std::collections::BTreeMap::from([("routing", routing), ("url", Some(url))]);
    Some(super::request_hash(&serde_json::to_value(parts).ok()?))
}

pub(crate) async fn finish(provider: &str, value: &Value, embedding: bool) -> Result<()> {
    let Some((observer, id)) = CONTEXT
        .try_with(|c| {
            (
                c.observer.clone(),
                c.current.try_lock().ok().and_then(|mut c| c.take()),
            )
        })
        .ok()
    else {
        return Ok(());
    };
    if let Some(id) = id {
        let (usage, notes) = analyze(provider, value, embedding);
        observer.finish_with_notes(&id, usage, &notes).await?;
        if let Some(model) = value["model"].as_str() {
            observer.reply_model(&id, model).await?;
        }
    }
    Ok(())
}

/// Why a reply cannot be billed at the standard rate, or is not an answer.
/// Each note is a fixed label, so it never carries provider text or JSON keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplyNote {
    ErrorObject,
    Refusal,
    UsageMissing,
    UnlistedUsageField,
    ServiceTierNotStated,
    ServiceTierNotStandard,
    ServiceTierMalformed,
    GeographyNotStated,
    GeographyNotStandard,
    GeographyMalformed,
    SpeedNotStandard,
    SpeedMalformed,
    ServerToolUse,
    OneHourCacheWrite,
    CacheCreationDetail,
    CacheWrite,
    InputDetail,
    InputDetailNull,
    OutputDetail,
    OutputDetailNull,
    TotalTokens,
    TotalTokensNull,
    ToolUse,
    InputCount,
    OutputCount,
    InputDetailNotStated,
    OutputDetailNotStated,
    TextDetail,
}

impl ReplyNote {
    pub fn label(self) -> &'static str {
        match self {
            Self::ErrorObject => "error_object",
            Self::Refusal => "refusal",
            Self::UsageMissing => "usage_missing",
            Self::UnlistedUsageField => "unlisted_usage_field",
            Self::ServiceTierNotStated => "service_tier_not_stated",
            Self::ServiceTierNotStandard => "service_tier_not_standard",
            Self::ServiceTierMalformed => "service_tier_malformed",
            Self::GeographyNotStated => "geography_not_stated",
            Self::GeographyNotStandard => "geography_not_standard",
            Self::GeographyMalformed => "geography_malformed",
            Self::SpeedNotStandard => "speed_not_standard",
            Self::SpeedMalformed => "speed_malformed",
            Self::ServerToolUse => "server_tool_use",
            Self::OneHourCacheWrite => "one_hour_cache_write",
            Self::CacheCreationDetail => "cache_creation_detail",
            Self::CacheWrite => "cache_write",
            Self::InputDetail => "input_detail",
            Self::InputDetailNull => "input_detail_null",
            Self::OutputDetail => "output_detail",
            Self::OutputDetailNull => "output_detail_null",
            Self::TotalTokens => "total_tokens",
            Self::TotalTokensNull => "total_tokens_null",
            Self::ToolUse => "tool_use",
            Self::InputCount => "input_count",
            Self::OutputCount => "output_count",
            Self::InputDetailNotStated => "input_detail_not_stated",
            Self::OutputDetailNotStated => "output_detail_not_stated",
            Self::TextDetail => "text_detail",
        }
    }

    /// Whether this note prevents automatic pricing against a standard tariff.
    pub fn makes_cost_unknown(self) -> bool {
        match self {
            Self::ErrorObject
            | Self::Refusal
            | Self::ToolUse
            | Self::UsageMissing
            | Self::InputCount
            | Self::OutputCount
            | Self::InputDetailNotStated
            | Self::OutputDetailNotStated
            | Self::ServiceTierNotStated
            | Self::GeographyNotStated => false,
            Self::UnlistedUsageField
            | Self::ServiceTierNotStandard
            | Self::ServiceTierMalformed
            | Self::GeographyNotStandard
            | Self::GeographyMalformed
            | Self::SpeedNotStandard
            | Self::SpeedMalformed
            | Self::ServerToolUse
            | Self::OneHourCacheWrite
            | Self::CacheCreationDetail
            | Self::CacheWrite
            | Self::InputDetail
            | Self::InputDetailNull
            | Self::OutputDetail
            | Self::OutputDetailNull
            | Self::TextDetail
            | Self::TotalTokens
            | Self::TotalTokensNull => true,
        }
    }

    /// Whether this note means the reported token counts cannot be trusted to
    /// reduce a token-budget reservation below its pre-send estimate.
    pub fn makes_counts_unreliable(self) -> bool {
        match self {
            Self::ErrorObject
            | Self::Refusal
            | Self::ToolUse
            | Self::ServiceTierNotStated
            | Self::ServiceTierNotStandard
            | Self::GeographyNotStated
            | Self::GeographyNotStandard
            | Self::SpeedNotStandard
            | Self::OneHourCacheWrite
            | Self::CacheWrite
            | Self::InputDetailNull
            | Self::OutputDetailNull
            | Self::InputDetailNotStated
            | Self::OutputDetailNotStated
            | Self::TotalTokensNull => false,
            Self::UsageMissing
            | Self::InputCount
            | Self::OutputCount
            | Self::UnlistedUsageField
            | Self::ServiceTierMalformed
            | Self::GeographyMalformed
            | Self::SpeedMalformed
            | Self::ServerToolUse
            | Self::CacheCreationDetail
            | Self::InputDetail
            | Self::OutputDetail
            | Self::TextDetail
            | Self::TotalTokens => true,
        }
    }
}

/// Whether the reported input and output token counts are complete, fit in
/// `u64`, and carry no note marking the counts unreliable. Unknown categories
/// without a justifying cost-unknown note stay unreliable (conservative for
/// observers that only receive `MoneyUsage`).
pub fn counts_reliable(usage: &MoneyUsage, notes: &[ReplyNote]) -> bool {
    let complete = usage
        .input
        .zip(usage.output)
        .and_then(|(i, o)| i.checked_add(o))
        .is_some();
    if !complete {
        return false;
    }
    if usage.unknown_categories && !notes.iter().any(|n| n.makes_cost_unknown()) {
        return false;
    }
    !notes.iter().any(|n| n.makes_counts_unreliable())
}

fn push_note(notes: &mut Vec<ReplyNote>, note: ReplyNote) {
    if !notes.contains(&note) {
        notes.push(note);
    }
}

/// Notes on one decoded reply, each at most once.
pub fn reply_notes(provider: &str, value: &Value, embedding: bool) -> Vec<ReplyNote> {
    analyze(provider, value, embedding).1
}

/// Keep only numeric accounting evidence. Never persist response content,
/// provider error text, prompts, credential references or arbitrary JSON.
pub fn usage(provider: &str, value: &Value, embedding: bool) -> MoneyUsage {
    analyze(provider, value, embedding).0
}

/// Note counts that contradict each other. The reported numbers stay as they are.
/// OpenAI cache counts are parts of the input. Anthropic cache counts are added
/// to it, so there only the sum can fail. Reasoning is part of the output in both.
fn check_parts(
    anthropic: bool,
    reported: &serde_json::Map<String, Value>,
    usage: &MoneyUsage,
    notes: &mut Vec<ReplyNote>,
) {
    let cache = usage
        .cache_read
        .unwrap_or(0)
        .checked_add(usage.cache_write.unwrap_or(0));
    let input_agrees = if anthropic {
        let own = reported.get("input_tokens").and_then(Value::as_u64);
        usage.cache_read.is_some()
            && usage.cache_write.is_some()
            && cache.is_some_and(|cache| cache.checked_add(own.unwrap_or(0)).is_some())
    } else {
        cache.is_some_and(|cache| usage.input.is_none_or(|input| cache <= input))
    };
    if !input_agrees {
        push_note(notes, ReplyNote::InputDetail);
    }
    if usage
        .reasoning
        .zip(usage.output)
        .is_some_and(|(reasoning, output)| reasoning > output)
    {
        push_note(notes, ReplyNote::OutputDetail);
    }
    if usage
        .input
        .zip(usage.output)
        .is_some_and(|(input, output)| input.checked_add(output).is_none())
    {
        push_note(notes, ReplyNote::TotalTokens);
    }
}

fn analyze(provider: &str, value: &Value, embedding: bool) -> (MoneyUsage, Vec<ReplyNote>) {
    if provider == "ollama" {
        return (
            MoneyUsage {
                input: value["prompt_eval_count"].as_u64(),
                output: if embedding {
                    Some(0)
                } else {
                    value["eval_count"].as_u64()
                },
                ..Default::default()
            },
            Vec::new(),
        );
    }
    let anthropic = provider == "anthropic";
    let mut notes = Vec::new();
    if anthropic {
        if value.get("type").and_then(Value::as_str) == Some("error")
            || value.get("error").is_some_and(|e| !e.is_null())
        {
            push_note(&mut notes, ReplyNote::ErrorObject);
        }
        if matches!(
            value.get("stop_reason").and_then(Value::as_str),
            Some("refusal" | "content_filter")
        ) || value.get("stop_details").is_some_and(|d| !d.is_null())
        {
            push_note(&mut notes, ReplyNote::Refusal);
        }
        let has_tool_use = value.get("stop_reason").and_then(Value::as_str) == Some("tool_use")
            || value
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|blocks| {
                    blocks.iter().any(|b| {
                        matches!(
                            b.get("type").and_then(Value::as_str),
                            Some("tool_use" | "server_tool_use" | "mcp_tool_use")
                        )
                    })
                });
        if has_tool_use {
            push_note(&mut notes, ReplyNote::ToolUse);
        }
    } else {
        if value.get("error").is_some_and(|e| !e.is_null()) {
            push_note(&mut notes, ReplyNote::ErrorObject);
        }
        let choices = value.get("choices").and_then(Value::as_array);
        let has_refusal = choices.is_some_and(|choices| {
            choices.iter().any(|choice| {
                matches!(
                    choice.get("finish_reason").and_then(Value::as_str),
                    Some("content_filter" | "refusal")
                ) || choice
                    .get("message")
                    .and_then(|m| m.get("refusal"))
                    .is_some_and(|r| !r.is_null())
                    || choice
                        .get("message")
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_array)
                        .is_some_and(|parts| {
                            parts
                                .iter()
                                .any(|p| p.get("type").and_then(Value::as_str) == Some("refusal"))
                        })
            })
        });
        if has_refusal {
            push_note(&mut notes, ReplyNote::Refusal);
        }
        let has_tool_use = choices.is_some_and(|choices| {
            choices.iter().any(|choice| {
                matches!(
                    choice.get("finish_reason").and_then(Value::as_str),
                    Some("tool_calls" | "function_call")
                ) || choice
                    .get("message")
                    .and_then(|m| m.get("tool_calls"))
                    .is_some_and(|t| match t {
                        Value::Null => false,
                        Value::Array(a) => !a.is_empty(),
                        _ => true,
                    })
                    || choice
                        .get("message")
                        .and_then(|m| m.get("function_call"))
                        .is_some_and(|f| !f.is_null())
            })
        });
        if has_tool_use {
            push_note(&mut notes, ReplyNote::ToolUse);
        }
        match value.get("service_tier") {
            None | Some(Value::Null) => {
                if !embedding {
                    push_note(&mut notes, ReplyNote::ServiceTierNotStated);
                }
            }
            Some(v) => match v.as_str() {
                Some("default") => {}
                Some(s) if !s.is_empty() => {
                    push_note(&mut notes, ReplyNote::ServiceTierNotStandard)
                }
                _ => push_note(&mut notes, ReplyNote::ServiceTierMalformed),
            },
        }
    }
    let Some(u) = value.get("usage").and_then(Value::as_object) else {
        push_note(&mut notes, ReplyNote::UsageMissing);
        if anthropic && !embedding {
            push_note(&mut notes, ReplyNote::ServiceTierNotStated);
            push_note(&mut notes, ReplyNote::GeographyNotStated);
        }
        let unknown_categories = notes.iter().any(|n| n.makes_cost_unknown());
        return (
            MoneyUsage {
                unknown_categories,
                ..Default::default()
            },
            notes,
        );
    };
    let mut result = MoneyUsage {
        input: u
            .get(if anthropic {
                "input_tokens"
            } else {
                "prompt_tokens"
            })
            .and_then(Value::as_u64),
        output: if embedding {
            Some(0)
        } else {
            u.get(if anthropic {
                "output_tokens"
            } else {
                "completion_tokens"
            })
            .and_then(Value::as_u64)
        },
        ..Default::default()
    };
    if embedding && !anthropic {
        result.input = u.get("prompt_tokens").and_then(Value::as_u64);
    }
    if result.input.is_none() {
        push_note(&mut notes, ReplyNote::InputCount);
    }
    if !embedding && result.output.is_none() {
        push_note(&mut notes, ReplyNote::OutputCount);
    }
    if anthropic {
        // These optional counts are additional to Anthropic's input_tokens.
        let optional = |key: &str| match u.get(key) {
            None => Some(0),
            Some(v) => v.as_u64(),
        };
        result.cache_read = optional("cache_read_input_tokens");
        result.cache_write = optional("cache_creation_input_tokens");
        result.input = result
            .input
            .zip(result.cache_read)
            .zip(result.cache_write)
            .and_then(|((i, r), w)| i.checked_add(r)?.checked_add(w));
    } else {
        let details = u.get("prompt_tokens_details");
        result.cache_read = details
            .and_then(|d| d.get("cached_tokens"))
            .and_then(Value::as_u64);
        result.cache_write = match details {
            // Details that cannot be read say nothing about cache writes.
            Some(d) if !d.is_object() => None,
            _ => match details.and_then(|d| d.get("cache_write_tokens")) {
                None => Some(0),
                Some(v) => v.as_u64(),
            },
        };
        result.reasoning = u
            .get("completion_tokens_details")
            .and_then(Value::as_object)
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(Value::as_u64);
    }
    // Unknown categories never silently become free. Details with a nonzero
    // unrecognized category require explicit reconciliation and a suitable tariff.
    let known = if anthropic {
        &[
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "cache_creation",
            "output_tokens_details",
            "server_tool_use",
            "service_tier",
            "inference_geo",
            "speed",
        ][..]
    } else {
        &[
            "prompt_tokens",
            "completion_tokens",
            "total_tokens",
            "prompt_tokens_details",
            "completion_tokens_details",
        ][..]
    };
    if u.keys().any(|k| !known.contains(&k.as_str())) {
        push_note(&mut notes, ReplyNote::UnlistedUsageField);
    }
    if anthropic {
        match u.get("service_tier") {
            None => {
                if !embedding {
                    push_note(&mut notes, ReplyNote::ServiceTierNotStated);
                }
            }
            Some(v) => match v.as_str() {
                Some("standard") => {}
                Some(s) if !s.is_empty() => {
                    push_note(&mut notes, ReplyNote::ServiceTierNotStandard)
                }
                _ => push_note(&mut notes, ReplyNote::ServiceTierMalformed),
            },
        }
        match u.get("inference_geo") {
            None => {
                if !embedding {
                    push_note(&mut notes, ReplyNote::GeographyNotStated);
                }
            }
            Some(v) => match v.as_str() {
                Some("global" | "not_available") => {}
                Some(s) if !s.is_empty() => push_note(&mut notes, ReplyNote::GeographyNotStandard),
                _ => push_note(&mut notes, ReplyNote::GeographyMalformed),
            },
        }
        if let Some(speed) = u.get("speed") {
            match speed.as_str() {
                Some("standard") => {}
                Some(s) if !s.is_empty() => push_note(&mut notes, ReplyNote::SpeedNotStandard),
                _ => push_note(&mut notes, ReplyNote::SpeedMalformed),
            }
        }
        if let Some(tools) = u.get("server_tool_use") {
            let zero_tools = tools.as_object().is_some_and(|obj| {
                obj.len() == 2
                    && obj.get("web_search_requests").and_then(Value::as_u64) == Some(0)
                    && obj.get("web_fetch_requests").and_then(Value::as_u64) == Some(0)
            });
            if !zero_tools {
                push_note(&mut notes, ReplyNote::ServerToolUse);
            }
        }
        if let Some(cc) = u.get("cache_creation") {
            let parsed = cc.as_object().filter(|obj| obj.len() == 2).and_then(|obj| {
                let five_m = obj.get("ephemeral_5m_input_tokens")?.as_u64()?;
                let one_h = obj.get("ephemeral_1h_input_tokens")?.as_u64()?;
                let total = five_m.checked_add(one_h)?;
                (Some(total) == result.cache_write).then_some(one_h)
            });
            match parsed {
                Some(0) => {}
                Some(_) => push_note(&mut notes, ReplyNote::OneHourCacheWrite),
                None => push_note(&mut notes, ReplyNote::CacheCreationDetail),
            }
        }
        if let Some(details) = u.get("output_tokens_details") {
            match details
                .as_object()
                .filter(|obj| obj.len() == 1)
                .and_then(|obj| obj.get("thinking_tokens"))
                .and_then(Value::as_u64)
            {
                Some(thinking) => result.reasoning = Some(thinking),
                None => push_note(&mut notes, ReplyNote::OutputDetail),
            }
        }
    } else {
        if let Some(total) = u.get("total_tokens") {
            if total.is_null() {
                push_note(&mut notes, ReplyNote::TotalTokensNull);
            } else {
                match total.as_u64() {
                    None => push_note(&mut notes, ReplyNote::TotalTokens),
                    Some(t) => {
                        if let (Some(i), Some(o)) = (result.input, result.output) {
                            if i.checked_add(o) != Some(t) {
                                push_note(&mut notes, ReplyNote::TotalTokens);
                            }
                        }
                    }
                }
            }
        }
        match u.get("prompt_tokens_details") {
            None => {
                if !embedding {
                    push_note(&mut notes, ReplyNote::InputDetailNotStated);
                }
            }
            Some(details) => match details.as_object() {
                Some(obj) => {
                    if !embedding && !obj.contains_key("cached_tokens") {
                        push_note(&mut notes, ReplyNote::InputDetailNotStated);
                    }
                    for (k, v) in obj {
                        match k.as_str() {
                            "cached_tokens" => {
                                if v.is_null() {
                                    push_note(&mut notes, ReplyNote::InputDetailNull);
                                } else if v.as_u64().is_none() {
                                    push_note(&mut notes, ReplyNote::InputDetail);
                                }
                            }
                            "cache_write_tokens" => match v.as_u64() {
                                Some(0) => {}
                                Some(_) => push_note(&mut notes, ReplyNote::CacheWrite),
                                None => push_note(&mut notes, ReplyNote::InputDetail),
                            },
                            "text_tokens" => match v.as_u64() {
                                Some(0) => {}
                                Some(_) => push_note(&mut notes, ReplyNote::TextDetail),
                                None => push_note(&mut notes, ReplyNote::InputDetail),
                            },
                            _ => {
                                if v.as_u64() != Some(0) {
                                    push_note(&mut notes, ReplyNote::InputDetail);
                                }
                            }
                        }
                    }
                }
                None => push_note(&mut notes, ReplyNote::InputDetail),
            },
        }
        match u.get("completion_tokens_details") {
            None => {
                if !embedding {
                    push_note(&mut notes, ReplyNote::OutputDetailNotStated);
                }
            }
            Some(details) => match details.as_object() {
                Some(obj) => {
                    if !embedding && !obj.contains_key("reasoning_tokens") {
                        push_note(&mut notes, ReplyNote::OutputDetailNotStated);
                    }
                    for (k, v) in obj {
                        match k.as_str() {
                            "reasoning_tokens" => {
                                if v.is_null() {
                                    push_note(&mut notes, ReplyNote::OutputDetailNull);
                                } else if v.as_u64().is_none() {
                                    push_note(&mut notes, ReplyNote::OutputDetail);
                                }
                            }
                            "text_tokens" => match v.as_u64() {
                                Some(0) => {}
                                Some(_) => push_note(&mut notes, ReplyNote::TextDetail),
                                None => push_note(&mut notes, ReplyNote::OutputDetail),
                            },
                            _ => {
                                if v.as_u64() != Some(0) {
                                    push_note(&mut notes, ReplyNote::OutputDetail);
                                }
                            }
                        }
                    }
                }
                None => push_note(&mut notes, ReplyNote::OutputDetail),
            },
        }
    }
    check_parts(anthropic, u, &result, &mut notes);
    result.unknown_categories = notes.iter().any(|note| note.makes_cost_unknown());
    (result, notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn a_failed_durable_begin_prevents_submission() {
        struct Refuse;
        #[async_trait::async_trait]
        impl AttemptObserver for Refuse {
            async fn begin(&self, _: &str) -> Result<String> {
                Err(KernelError::Storage("fictional accounting failure".into()))
            }
            async fn finish(&self, _: &str, _: MoneyUsage) -> Result<()> {
                panic!("no attempt was sent")
            }
        }
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { "unused" }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        let result = CONTEXT
            .scope(
                Context::new(Arc::new(Refuse), None),
                super::super::send_with_retry(|| client.post(&endpoint), 2),
            )
            .await;
        server.abort();
        assert!(matches!(result, Err(KernelError::Storage(_))));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn numeric_evidence_preserves_unknowns_and_inclusive_categories() {
        let v = json!({"usage":{"prompt_tokens":10,"completion_tokens":20,"total_tokens":30,
            "prompt_tokens_details":{"cached_tokens":4},"completion_tokens_details":{"reasoning_tokens":8}}});
        let u = usage("openai", &v, false);
        assert_eq!(
            (u.input, u.output, u.cache_read, u.reasoning),
            (Some(10), Some(20), Some(4), Some(8))
        );
        assert!(!u.unknown_categories);
        let u = usage(
            "anthropic",
            &json!({"usage":{"input_tokens":3,"output_tokens":4,"cache_read_input_tokens":5,"cache_creation_input_tokens":2}}),
            false,
        );
        assert_eq!(u.input, Some(10));
        assert!(
            usage(
                "openai",
                &json!({"usage":{"prompt_tokens":1,"completion_tokens":2,"context_tokens":3}}),
                false
            )
            .unknown_categories
        );
        assert!(usage("openai",&json!({"usage":{"prompt_tokens":1,"completion_tokens":2,"completion_tokens_details":{"audio_tokens":3}}}),false).unknown_categories);
        assert_eq!(
            usage("openai", &json!({"usage":{"prompt_tokens":-1}}), false).input,
            None
        );
        assert_eq!(usage("openai", &json!({}), false), MoneyUsage::default());
        assert_eq!(
            usage(
                "openai",
                &json!({"usage":{"prompt_tokens":7,"total_tokens":7}}),
                true
            )
            .output,
            Some(0)
        );
        assert_eq!(
            usage(
                "ollama",
                &json!({"prompt_eval_count":0,"eval_count":0}),
                false
            )
            .input,
            Some(0)
        );
        assert_eq!(
            usage(
                "anthropic",
                &json!({"usage":{"input_tokens":u64::MAX,"cache_read_input_tokens":1}}),
                false
            )
            .input,
            None
        );
    }

    #[test]
    fn route_identity_separates_routing_without_hashing_credentials() {
        assert_ne!(
            route_identity("http://localhost/api/chat", None),
            route_identity("http://localhost/api/embed", None)
        );
        assert_ne!(
            route_identity("https://example.invalid/chat", None),
            route_identity("https://example.invalid/chat", Some("fictional-downstream"))
        );
        for url in [
            "https://user:secret@example.invalid/chat",
            "https://example.invalid/chat?key=sentinel",
        ] {
            assert_eq!(route_identity(url, None), None);
        }
        assert!(
            route_identity("https://example.invalid/chat?api-version=2026-01-01", None).is_some()
        );
    }
}
