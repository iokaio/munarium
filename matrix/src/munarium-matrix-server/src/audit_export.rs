// SPDX-License-Identifier: Apache-2.0
//! Operator-only journal export. A delivery can occupy its own connection
//! for the duration of one attempt without borrowing from a request pool.
use crate::{config::Config, state::AppState};
use chrono::{DateTime, Utc};
use munarium_matrix_server_client::{OutboundPolicy, OutboundTls};
use munarium_matrix_store::{
    audit_export::{sweep, Form, Status, Stream},
    session,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    collections::HashSet,
    sync::{atomic::Ordering, Arc, Mutex},
    time::Duration,
};
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};

mod syslog;
#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u8,
    destinations: Vec<Destination>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    name: String,
    form: Form,
    address: String,
    #[serde(default, deserialize_with = "explicit")]
    credential: Option<Credential>,
    #[serde(default, deserialize_with = "explicit")]
    enterprise: Option<u32>,
    #[serde(default, deserialize_with = "explicit")]
    client_certificate: Option<String>,
    #[serde(default, deserialize_with = "explicit")]
    client_key: Option<String>,
    #[serde(default, deserialize_with = "explicit")]
    tenants: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Credential {
    Env(String),
    File(String),
}

// Only omission selects a default. An explicit null is a configuration error.
fn explicit<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

impl Credential {
    async fn read(&self) -> Result<reqwest::header::HeaderValue, &'static str> {
        let err = "credential";
        let text = match self {
            Self::Env(key)
                if !key.is_empty()
                    && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
            {
                std::env::var(key).map_err(|_| err)?
            }
            Self::File(path) => {
                use tokio::io::AsyncReadExt;
                let file = tokio::fs::File::open(path).await.map_err(|_| err)?;
                let mut text = String::new();
                file.take(8193)
                    .read_to_string(&mut text)
                    .await
                    .map_err(|_| err)?;
                text
            }
            _ => return Err(err),
        };
        let value = text.trim_end_matches(['\n', '\r']);
        if value.is_empty() || text.len() > 8192 || !value.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(err);
        }
        let mut header =
            reqwest::header::HeaderValue::from_str(&format!("Bearer {value}")).map_err(|_| err)?;
        header.set_sensitive(true);
        Ok(header)
    }
}

struct Slot {
    stream: Stream,
    transport: Transport,
}
enum Transport {
    Http {
        address: String,
        credential: Credential,
    },
    Syslog(Box<syslog::Endpoint>),
}

pub(crate) struct Export {
    slots: Vec<Slot>,
    client: reqwest::Client,
}

impl Export {
    pub async fn load(config: &Config) -> Result<Option<Self>, &'static str> {
        if !config.role.serves_control() {
            return Ok(None);
        }
        let Some(path) = std::env::var_os("MUNARIUM_MATRIX_AUDIT_EXPORT_FILE") else {
            return Ok(None);
        };
        let data = tokio::fs::read(path)
            .await
            .map_err(|_| "cannot read audit export file")?;
        Self::parse(&data, &config.transport.outbound)
            .await
            .map(Some)
    }

    async fn parse(data: &[u8], policy: &OutboundTls) -> Result<Self, &'static str> {
        let config: File = serde_json::from_slice(data)
            .map_err(|_| "invalid audit export JSON or unknown member")?;
        if config.version != 1 || !(1..=16).contains(&config.destinations.len()) {
            return Err("audit export expects version 1 and 1 to 16 destinations");
        }
        let mut names = HashSet::new();
        let mut slots = Vec::new();
        for mut dest in config.destinations {
            if !(1..=64).contains(&dest.name.len())
                || !dest
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                || !names.insert(dest.name.clone())
            {
                return Err("invalid or duplicate audit destination name");
            }

            if let Some(list) = &mut dest.tenants {
                if list.is_empty() || list.iter().any(|t| t.is_empty() || t.len() > 256) {
                    return Err("invalid audit tenant list");
                }
                list.sort();
                list.dedup();
            }
            let (definition, transport) = if dest.form == Form::Syslog {
                let endpoint = syslog::Endpoint::configure(&mut dest, policy).await?;
                (
                    json!(["syslog", dest.address, dest.tenants, dest.enterprise]),
                    Transport::Syslog(Box::new(endpoint)),
                )
            } else {
                if dest.enterprise.is_some()
                    || dest.client_certificate.is_some()
                    || dest.client_key.is_some()
                {
                    return Err("syslog fields on an HTTP destination");
                }

                let bad =
                    "audit destination requires HTTPS without user information, query or fragment \
                (optional TLS permits loopback HTTP)";
                let url = reqwest::Url::parse(&dest.address).map_err(|_| bad)?;
                let loopback = url.host_str().is_some_and(|s| {
                    s.trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
                });
                if !url.has_host()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                    || !(url.scheme() == "https"
                        || (url.scheme() == "http"
                            && loopback
                            && policy.policy() == OutboundPolicy::Optional))
                {
                    return Err(bad);
                }

                let credential = dest.credential.ok_or("missing audit credential")?;
                credential
                    .read()
                    .await
                    .map_err(|_| "missing or invalid audit credential")?;
                let address = url.to_string();
                (
                    json!([dest.form, address, dest.tenants]),
                    Transport::Http {
                        address,
                        credential,
                    },
                )
            };
            slots.push(Slot {
                stream: Stream {
                    form: dest.form,
                    name: dest.name,
                    definition: definition.to_string(),
                    tenants: dest.tenants,
                },
                transport,
            });
        }
        let client = policy
            .client_builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| "cannot build audit client")?;
        Ok(Self { slots, client })
    }
}

fn transport(e: reqwest::Error) -> &'static str {
    use std::error::Error;
    if e.is_timeout() {
        return "timeout";
    }
    let mut source = e.source();
    while let Some(cause) = source {
        if cause.is::<rustls::Error>() {
            return "tls";
        }
        source = cause.source();
    }
    "network"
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

async fn deliver(
    client: &reqwest::Client,
    dest: &Slot,
    bytes: &[u8],
    wait: &mut Option<u64>,
) -> Result<i64, &'static str> {
    let (address, auth) = match &dest.transport {
        Transport::Syslog(endpoint) => return endpoint.send(bytes).await,
        Transport::Http {
            address,
            credential,
        } => (address, credential.read().await?),
    };
    let mut response = client
        .post(address)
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

    if dest.stream.form == Form::Otlp {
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

impl Slot {
    async fn step(
        &self,
        pool: &PgPool,
        client: &reqwest::Client,
        status: &Mutex<Status>,
    ) -> Result<bool, sqlx::Error> {
        let Some((mut next, ready)) = self.stream.prepare(pool).await? else {
            return Ok(false);
        };
        *status.lock().expect("audit status") = next.clone();
        if !ready || !next.pending {
            return Ok(ready);
        }
        let Some(attempt) = self.stream.claim(pool).await? else {
            return Ok(false);
        };
        let mut after = None;
        let result = timeout(
            Duration::from_secs(6),
            deliver(client, self, &attempt.bytes, &mut after),
        )
        .await
        .unwrap_or(Err("timeout"));
        let fast = match result {
            Ok(0) => {
                let at = attempt.complete().await?;
                next = Status {
                    last_success: Some(at),
                    ..Default::default()
                };
                true
            }
            Ok(reported) => {
                attempt.partial(reported).await?;
                next = Status {
                    last_success: next.last_success,
                    failure: Some("receiver_rejected".into()),
                    ..Default::default()
                };
                false
            }
            Err(reason) => {
                let reason = if next.failure.as_deref() == Some("receiver_rejected") {
                    "receiver_rejected"
                } else {
                    reason
                };
                attempt.retry(reason, after).await?;
                next.failure = Some(reason.into());
                false
            }
        };
        *status.lock().expect("audit status") = next;
        Ok(fast)
    }
}

pub(crate) fn spawn(
    state: Arc<AppState>,
    export: Option<Export>,
    workers: &mut Vec<JoinHandle<()>>,
) {
    if !state.config.role.serves_control() {
        return;
    }
    let count = export.as_ref().map_or(0, |e| e.slots.len());
    let pool = session::pool_options(session::IDLE_TRANSACTION)
        .max_connections(count as u32 + 1)
        .acquire_timeout(Duration::from_secs(3))
        .connect_lazy_with((*state.store.pool().connect_options()).clone());
    let statuses = state.metrics.audit.get_or_init(|| {
        export
            .iter()
            .flat_map(|e| &e.slots)
            .map(|s| (s.stream.form, Arc::default()))
            .collect()
    });
    if let Some(export) = export {
        for (slot, (_, status)) in export.slots.into_iter().zip(statuses) {
            let (state, pool, client, status) = (
                state.clone(),
                pool.clone(),
                export.client.clone(),
                Arc::clone(status),
            );
            workers.push(tokio::spawn(async move {
                while !state.draining.load(Ordering::Relaxed) {
                    match slot.step(&pool, &client, &status).await {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(_) => {
                            status.lock().expect("audit status").failure = Some("store".into())
                        }
                    }
                    sleep(Duration::from_secs(1)).await;
                }
            }));
        }
    }
    // Expire indexed rows even after the file is removed.
    workers.push(tokio::spawn(async move {
        while !state.draining.load(Ordering::Relaxed) {
            match sweep(&pool).await {
                Ok(n) if n >= 2048 => continue,
                Err(_) => state
                    .metrics
                    .inc("munarium_matrix_audit_export_cleanup_failures_total", &[]),
                _ => {}
            }
            for _ in 0..30 {
                if state.draining.load(Ordering::Relaxed) {
                    return;
                }
                sleep(Duration::from_secs(1)).await;
            }
        }
    }));
}

pub(crate) type Gauges = std::sync::OnceLock<Vec<(Form, Arc<Mutex<Status>>)>>;

pub(crate) fn render(gauges: &Gauges, out: &mut String) {
    let Some(slots) = gauges.get().filter(|s| !s.is_empty()) else {
        return;
    };
    let snapshot: Vec<_> = slots
        .iter()
        .map(|(_, s)| s.lock().expect("audit status").clone())
        .collect();
    let now = Utc::now();
    for metric in [
        "lag_seconds",
        "pending",
        "last_success_seconds",
        "last_write_seconds",
        "failure",
    ] {
        let name = format!("munarium_matrix_audit_export_{metric}");
        if metric == "last_write_seconds" {
            if !slots.iter().any(|(form, _)| *form == Form::Syslog) {
                continue;
            }
            out.push_str(&format!("# HELP {name} Last syslog write to the TLS connection in Unix seconds. No receiver acknowledgment.\n"));
        }
        out.push_str(&format!("# TYPE {name} gauge\n"));
        for (i, status) in snapshot.iter().enumerate() {
            let slot = i + 1;
            let value = match metric {
                "pending" => i64::from(status.pending),
                "last_write_seconds" if slots[i].0 != Form::Syslog => continue,
                "last_success_seconds" if slots[i].0 == Form::Syslog => 0,
                "last_success_seconds" | "last_write_seconds" => {
                    status.last_success.map_or(0, |t| t.timestamp())
                }
                "lag_seconds" => status.oldest.map_or(0, |t| (now - t).num_seconds().max(0)),
                _ => {
                    let reason = match status.failure.as_deref() {
                        None => "none",
                        Some(
                            r @ ("configuration" | "network" | "timeout" | "tls" | "refused"
                            | "response" | "receiver_rejected" | "redirect" | "credential"
                            | "store"),
                        ) => r,
                        _ => "other",
                    };
                    let failed = u8::from(status.failure.is_some());
                    out.push_str(&format!(
                        "{name}{{slot=\"{slot}\",reason=\"{reason}\"}} {failed}\n"
                    ));
                    continue;
                }
            };
            out.push_str(&format!("{name}{{slot=\"{slot}\"}} {value}\n"));
        }
    }
}
