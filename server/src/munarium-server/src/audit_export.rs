// SPDX-License-Identifier: Apache-2.0
//! Opt-in, durable audit export. No receiver work runs on the request pool.
use chrono::{DateTime, Utc};
use munarium_providers::outbound::OutboundPolicy;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

mod store;
mod syslog;
mod wire;
pub(crate) use store::spawn_cleanup;
use store::*;
#[cfg(test)]
pub(crate) use wire::known_action;
pub(crate) use wire::known_grpc;
use wire::*;
#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u8,
    destinations: Vec<Destination>,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Form {
    Https,
    Otlp,
    Syslog,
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
    #[serde(skip)]
    syslog: Option<syslog::Endpoint>,
    #[serde(default, deserialize_with = "explicit")]
    tenants: Option<Vec<String>>,
    #[serde(default, deserialize_with = "explicit")]
    sources: Option<Vec<String>>,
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

impl Destination {
    fn accepts(&self, tenant: &str, source: &str) -> bool {
        self.tenants
            .as_ref()
            .is_none_or(|ts| ts.iter().any(|t| t == tenant))
            && self
                .sources
                .as_ref()
                .is_none_or(|ss| ss.iter().any(|s| s == source))
    }
}

pub(crate) struct Export {
    destinations: Vec<Arc<Slot>>,
    client: reqwest::Client,
}

impl Export {
    pub async fn load(
        policy: &OutboundPolicy,
        postgres: bool,
    ) -> Result<Option<Self>, &'static str> {
        let Some(path) = std::env::var_os(crate::settings::AUDIT_EXPORT_FILE.name) else {
            return Ok(None);
        };
        if !postgres {
            return Err(crate::postgres_only::AUDIT_EXPORT.error);
        }
        let data = tokio::fs::read(path)
            .await
            .map_err(|_| "cannot read audit export file")?;
        Self::parse(&data, policy).await.map(Some)
    }

    async fn parse(data: &[u8], policy: &OutboundPolicy) -> Result<Self, &'static str> {
        let config: Config = serde_json::from_slice(data)
            .map_err(|_| "invalid audit export JSON or unknown member")?;
        if config.version != 1 || !(1..=16).contains(&config.destinations.len()) {
            return Err("audit export expects version 1 and 1 to 16 destinations");
        }
        let mut names = HashSet::new();
        let mut destinations = Vec::new();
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
            if dest.form == Form::Syslog {
                dest.syslog = Some(syslog::Endpoint::configure(&mut dest, policy).await?);
            } else {
                if dest.enterprise.is_some()
                    || dest.client_certificate.is_some()
                    || dest.client_key.is_some()
                {
                    return Err("syslog settings on an HTTP destination");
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
                        || (url.scheme() == "http" && loopback && policy.allows_plaintext()))
                {
                    return Err(bad);
                }
                dest.address = url.to_string();
                dest.credential
                    .as_ref()
                    .ok_or("missing audit credential")?
                    .read()
                    .await
                    .map_err(|_| "missing or invalid audit credential")?;
            }
            if dest
                .tenants
                .as_ref()
                .is_some_and(|t| t.is_empty() || t.iter().any(|s| s.is_empty() || s.len() > 256))
                || dest.sources.as_ref().is_some_and(|t| {
                    t.is_empty()
                        || t.iter().any(|s| {
                            !matches!(
                                s.as_str(),
                                "interactions"
                                    | "console_actions"
                                    | "mcp_invocations"
                                    | "audit_trace_reads"
                            )
                        })
                })
            {
                return Err("invalid audit tenant or source list");
            }
            for list in [&mut dest.tenants, &mut dest.sources].into_iter().flatten() {
                list.sort_unstable();
                list.dedup();
            }
            // Pin a delivery stream independently of the file layout and the
            // credential source. The parsed URL normalizes host and default port.
            let spec = match dest.form {
                Form::Syslog => json!([
                    "syslog",
                    dest.address,
                    dest.tenants,
                    dest.sources,
                    dest.enterprise
                ]),
                Form::Https => json!(["https", dest.address, dest.tenants, dest.sources]),
                Form::Otlp => json!(["otlp", dest.address, dest.tenants, dest.sources]),
            };
            destinations.push(Arc::new(Slot {
                definition: hex::encode(Sha256::digest(spec.to_string())),
                dest,
                losses: Default::default(),
                status: Default::default(),
            }));
        }
        let client = policy
            .client_builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .connect_timeout(Duration::from_secs(2))
            .build()
            .map_err(|_| "audit client unavailable")?;
        Ok(Self {
            destinations,
            client,
        })
    }

    /// Connections beside the pool for requests, counted in `crate::sizing`.
    pub fn connections(&self) -> u32 {
        self.destinations.len() as u32 + 1
    }

    pub fn start(self, state: &crate::state::AppState) -> Result<(), &'static str> {
        let serving = state
            .pg_pool()
            .ok_or(crate::postgres_only::AUDIT_EXPORT.error)?;
        let pool = munarium_store_pg::session::beside(serving, self.connections())
            .acquire_timeout(Duration::from_secs(3))
            .connect_lazy_with((*serving.connect_options()).clone());
        state
            .metrics
            .export
            .0
            .set(self.destinations.clone())
            .map_err(|_| "audit export already started")?;
        for slot in self.destinations {
            let pool = pool.clone();
            let client = self.client.clone();
            state.workers.start(async move {
                loop {
                    let fast = match tick(&pool, &slot, &slot.definition, &client).await {
                        Ok(fast) => fast,
                        Err(_) => {
                            slot.update(|s| {
                                if s.failure != "receiver_rejected" {
                                    s.failure = "database".into();
                                }
                            });
                            false
                        }
                    };
                    tokio::time::sleep(Duration::from_millis(if fast { 10 } else { 1000 })).await;
                }
            });
        }
        Ok(())
    }
}

struct Slot {
    definition: String,
    dest: Destination,
    losses: [AtomicU64; 2],
    status: Mutex<Status>,
}
#[derive(Default)]
struct Status {
    oldest: Option<DateTime<Utc>>,
    last_success: Option<DateTime<Utc>>,
    pending: bool,
    failure: String,
}
impl Slot {
    fn update<R>(&self, f: impl FnOnce(&mut Status) -> R) -> R {
        f(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[derive(Default)]
pub(crate) struct Monitor(OnceLock<Vec<Arc<Slot>>>);

impl Monitor {
    pub fn enabled(&self) -> bool {
        self.0.get().is_some()
    }

    pub fn loss(&self, tenant: &str, insert: bool) {
        for s in self.0.get().into_iter().flatten() {
            if s.dest.accepts(tenant, "interactions") {
                s.losses[usize::from(insert)].fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn snapshot(&self) -> Vec<(usize, i64, i64, bool, String, bool)> {
        self.0
            .get()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(i, slot)| {
                slot.update(|s| {
                    let age = s
                        .oldest
                        .map_or(0, |at| (Utc::now() - at).num_seconds().max(0));
                    let last = s.last_success.map_or(0, |at| at.timestamp());
                    let reason = match s.failure.as_str() {
                        "" => "none",
                        f @ ("tls" | "network" | "timeout" | "credential" | "receiver_rejected"
                        | "refused" | "response" | "redirect" | "database"
                        | "configuration") => f,
                        _ => "unknown",
                    };
                    (
                        i + 1,
                        age,
                        last,
                        s.pending,
                        reason.to_owned(),
                        slot.dest.form == Form::Syslog,
                    )
                })
            })
            .collect()
    }

    pub fn samples(&self) -> Vec<crate::scale_diagnostics::Sample> {
        let mut out = Vec::new();
        for (i, age, last, pending, reason, syslog) in self.snapshot() {
            let slot = format!("slot=\"{i}\"");
            out.push((
                "munarium_audit_export_delay_seconds",
                slot.clone(),
                age.to_string(),
            ));
            out.push((
                "munarium_audit_export_last_success_seconds",
                slot.clone(),
                if syslog { 0 } else { last }.to_string(),
            ));
            if syslog {
                out.push((
                    "munarium_audit_export_last_write_seconds",
                    slot.clone(),
                    last.to_string(),
                ));
            }
            out.push((
                "munarium_audit_export_stored_batches",
                slot.clone(),
                u8::from(pending).to_string(),
            ));
            out.push((
                "munarium_audit_export_failure",
                format!("{slot},class=\"{reason}\""),
                u8::from(reason != "none").to_string(),
            ));
        }
        out.sort_by_key(|r| r.0);
        out
    }

    pub fn health(&self) -> String {
        if !self.enabled() {
            return String::new();
        }
        let mut out = String::from("<h2>Audit export (all tenants)</h2><div class=\"card\">");
        for (i, age, last, pending, reason, syslog) in self.snapshot() {
            let success = DateTime::from_timestamp(last, 0)
                .filter(|_| last != 0)
                .map_or_else(|| "never".into(), |t| t.to_rfc3339());
            let label = if syslog {
                "last success unknown · last written to TLS (receipt unknown)"
            } else {
                "last success"
            };
            out.push_str(&format!("<p>Destination {i} · delay {age} s · {label} {success} · stored batches {} · failure {reason}</p>",u8::from(pending)));
        }
        out.push_str("</div>");
        out
    }
}
