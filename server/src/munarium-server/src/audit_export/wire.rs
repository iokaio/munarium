// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_providers::outbound::tls_reason;
use std::{collections::HashSet, sync::LazyLock};

pub(super) const MAX_BYTES: usize = 262_144;

#[derive(sqlx::FromRow)]
pub(super) struct Event {
    pub writer: i64,
    pub serial: i64,
    pub source: String,
    pub tenant_id: Option<String>,
    pub recorded_at: DateTime<Utc>,
    pub metadata: Option<Value>,
    pub destination: Option<String>,
}

fn known_route(route: &str) -> bool {
    static PATHS: LazyLock<HashSet<String>> =
        LazyLock::new(|| crate::openapi::doc().paths.paths.into_keys().collect());
    route.split_once(' ').is_some_and(|(method, path)| {
        matches!(
            method,
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
        ) && PATHS.contains(path)
    })
}

pub(crate) fn known_grpc(method: &str) -> bool {
    // Read names from the same descriptor the Server publishes. Never
    // fall back to an incoming RPC path, even on a successful response.
    static METHODS: LazyLock<HashSet<String>> = LazyLock::new(|| {
        use prost::Message;
        #[derive(Message)]
        struct Files {
            #[prost(message, repeated, tag = "1")]
            files: Vec<File>,
        }
        #[derive(Message)]
        struct File {
            #[prost(string, tag = "2")]
            package: String,
            #[prost(message, repeated, tag = "6")]
            services: Vec<Service>,
        }
        #[derive(Message)]
        struct Service {
            #[prost(string, tag = "1")]
            name: String,
            #[prost(message, repeated, tag = "2")]
            methods: Vec<Method>,
        }
        #[derive(Message)]
        struct Method {
            #[prost(string, tag = "1")]
            name: String,
        }
        let mut paths = HashSet::new();
        if let Ok(set) = Files::decode(munarium_proto::FILE_DESCRIPTOR_SET) {
            for file in set.files {
                if file.package != "mmp.v1" {
                    continue;
                }
                for service in file.services {
                    for method in service.methods {
                        paths.insert(format!("/mmp.v1.{}/{}", service.name, method.name));
                    }
                }
            }
        }
        paths
    });
    METHODS.contains(method)
}

pub(crate) fn known_action(action: &str) -> bool {
    matches!(
        action,
        "sign-in"
            | "sign-out"
            | "sign-in.refused"
            | "token.issue"
            | "token.revoke"
            | "console-session.revoke"
            | "approval.file"
            | "approval.approve"
            | "approval.decline"
            | "review.change"
            | "run.step.approve"
            | "inference.check"
            | "inference.enroll"
            | "inference.rollback"
            | "inference.probe"
            | "collection.index.activate"
            | "mcp.tool-set.change"
            | "mcp.tool-set.create"
            | "mcp.tool-set.update"
            | "mcp.tool-set.enable"
            | "mcp.tool-set.disable"
            | "mcp.tool-set.retire"
            | "matrix.source.introspect"
            | "matrix.asset.validate"
            | "matrix.asset.export"
            | "matrix.asset.apply"
            | "matrix.denial.acknowledge"
            | "matrix.docsource.reset-pass"
            | "matrix.docsource.sync"
            | "matrix.mapping.demote"
            | "matrix.mapping.promote"
            | "matrix.mapping.rollback"
            | "matrix.mapping.run"
            | "matrix.querydoc.run"
            | "matrix.source.probe"
            | "matrix.source.sync"
            | "matrix.verify"
    )
}

impl Event {
    pub fn record(&self) -> Value {
        let mut result = json!({"version":1,"source":self.source,"event":self.serial.to_string(),
            "at":self.recorded_at});
        if let Some(t) = &self.tenant_id {
            if t.len() > 256 {
                result["gap"] = json!("tenant_too_long");
                return result;
            }
            result["tenant"] = json!(t);
        }
        let Some(m) = &self.metadata else {
            result["gap"] = json!("retention");
            return result;
        };
        // A fixed list per source, including for rows written by an older build.
        let keys: &[&str] = match self.source.as_str() {
            "interactions" if m["plane"] == "grpc" => &["plane", "status", "latency_ms", "method"],
            "interactions" => &["plane", "status", "latency_ms", "route"],
            "console_actions" => &[
                "auth_kind",
                "product",
                "action",
                "outcome",
                "duration_ms",
                "phase",
                "approval_id",
            ],
            "mcp_invocations" => &["tool", "form"],
            "capture" if m["gap"] == "capture_off" => &["gap", "start", "end"],
            "capture" => &["gap", "count"],
            _ => &[],
        };
        for &key in keys {
            let field = &m[key];
            let keep = match key {
                "approval_id" => {
                    matches!(
                        m["action"].as_str(),
                        Some("approval.file" | "approval.approve" | "approval.decline")
                    ) && field.as_str().is_some_and(|id| {
                        uuid::Uuid::parse_str(id).is_ok_and(|key| key.to_string() == id)
                    })
                }
                "route" => field.as_str().is_some_and(known_route),
                "method" => field.as_str().is_some_and(known_grpc),
                "action" => field.as_str().is_some_and(known_action),
                "tool" => field
                    .as_str()
                    .is_some_and(|s| crate::mcp_tools::CATALOG.iter().any(|t| t.name == s)),
                _ => !field.is_null(),
            };
            if keep {
                result[key] = field.clone();
            } else if matches!(key, "route" | "method" | "action" | "tool") {
                result[key] = json!("unlisted");
            }
        }
        result
    }
}

pub(super) fn encode(
    form: Form,
    number: i64,
    previous: &str,
    records: &[Value],
) -> (Vec<u8>, String) {
    let build = |hash: &str| {
        let doc = match form {
            Form::Https | Form::Syslog => {
                json!({"version":1,"number":number,"previous":previous,"hash":hash,"records":records})
            }
            Form::Otlp => {
                let logs: Vec<_> = records
                    .iter()
                    .map(|r| json!({"body":{"stringValue":r.to_string()}}))
                    .collect();
                json!({"resourceLogs":[{"scopeLogs":[{
                    "scope":{"name":"munarium.audit","version":"1","attributes":[
                        {"key":"audit.number","value":{"intValue":number.to_string()}},
                        {"key":"audit.previous","value":{"stringValue":previous}},
                        {"key":"audit.hash","value":{"stringValue":hash}}
                    ]},"logRecords":logs
                }]}]})
            }
        };
        doc.to_string().into_bytes()
    };
    let hash = hex::encode(Sha256::digest(build(&"0".repeat(64))));
    (build(&hash), hash)
}

fn transport(e: reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timeout"
    } else if tls_reason(&e).is_some() {
        "tls"
    } else {
        "network"
    }
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    value.parse().ok().or_else(|| {
        let when = DateTime::parse_from_rfc2822(value)
            .ok()?
            .with_timezone(&Utc);
        (when - Utc::now()).num_seconds().try_into().ok()
    })
}

pub(super) async fn deliver(
    client: &reqwest::Client,
    dest: &Destination,
    bytes: &[u8],
    wait: &mut Option<u64>,
) -> Result<i64, &'static str> {
    if let Some(endpoint) = &dest.syslog {
        return endpoint.send(dest, bytes).await;
    }
    let auth = dest.credential.as_ref().ok_or("credential")?.read().await?;
    let mut response = client
        .post(&dest.address)
        .header(reqwest::header::AUTHORIZATION, auth)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(bytes.to_owned())
        .send()
        .await
        .map_err(transport)?;
    let status = response.status();
    if status.is_redirection() {
        return Err("redirect");
    }
    if !status.is_success() {
        // Even a credential refusal can become deliverable after rotation.
        // Keep the exact pending batch and retry every whole-batch refusal.
        *wait = retry_after(response.headers());
        return Err("refused");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if body.len() + chunk.len() > 65536 {
            return Err("response");
        }
        body.extend_from_slice(&chunk);
    }
    if dest.form == Form::Otlp {
        if status.as_u16() != 200 {
            return Err("response");
        }
        let result: Value = serde_json::from_slice(&body).map_err(|_| "response")?;
        let fields = result.as_object().ok_or("response")?;
        if fields.is_empty() {
            return Ok(0);
        }
        if fields.len() != 1 {
            return Err("response");
        }
        let partial = fields
            .get("partialSuccess")
            .or_else(|| fields.get("partial_success"))
            .and_then(Value::as_object)
            .ok_or("response")?;
        if partial.keys().any(|k| {
            !matches!(
                k.as_str(),
                "rejectedLogRecords" | "rejected_log_records" | "errorMessage" | "error_message"
            )
        }) || (partial.contains_key("rejectedLogRecords")
            && partial.contains_key("rejected_log_records"))
        {
            return Err("response");
        }
        // OTLP JSON encodes int64 as a decimal string. A zero count,
        // including a warning, acknowledges all the records.
        if let Some(n) = partial
            .get("rejectedLogRecords")
            .or_else(|| partial.get("rejected_log_records"))
        {
            return n
                .as_i64()
                .or_else(|| n.as_str()?.parse().ok())
                .filter(|v| *v >= 0)
                .ok_or("response");
        }
    }
    Ok(0)
}
