// SPDX-License-Identifier: Apache-2.0
//! Local implementation of the telemetry profile. Audit records never use this formatter.
pub(crate) mod output;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{json, Map, Value};
use std::{
    env, fmt,
    sync::{Arc, OnceLock},
};
use tracing::{Event, Subscriber};
use tracing_subscriber::{
    fmt::{
        format::{JsonFields, Writer},
        FmtContext, FormatEvent, FormatFields, FormattedFields,
    },
    registry::LookupSpan,
    EnvFilter,
};

const SERVICE: &str = "munarium-server";

#[derive(Clone)]
enum Tenants {
    Plain,
    Redacted(Option<Arc<hmac::Key>>),
}
static TENANTS: OnceLock<Tenants> = OnceLock::new();

impl Tenants {
    fn display(&self, id: &str) -> Option<String> {
        match self {
            Self::Plain => Some(id.to_owned()),
            Self::Redacted(key) => key
                .as_ref()
                .map(|key| hex::encode(hmac::sign(key, id.as_bytes()))),
        }
    }
}

pub(crate) fn tenant(id: &str) -> Option<String> {
    TENANTS.get().unwrap_or(&Tenants::Plain).display(id)
}

pub(crate) fn init() {
    let filter_name = crate::settings::LOG.name;
    let format_name = crate::settings::LOG_FORMAT.name;
    let mut warnings = Vec::new();
    let filter = match env::var(filter_name) {
        Err(env::VarError::NotPresent) => EnvFilter::new("info"),
        value => value
            .ok()
            .filter(|v| !v.trim().is_empty())
            .and_then(|v| EnvFilter::try_new(v).ok())
            .unwrap_or_else(|| {
                warnings.push((
                    filter_name,
                    "a tracing filter such as info or info,munarium_server=debug",
                    "info",
                ));
                EnvFilter::new("info")
            }),
    };
    let json = match env::var(format_name).as_deref() {
        Ok("json") => true,
        Ok("text" | "pretty") | Err(env::VarError::NotPresent) => false,
        _ => {
            warnings.push((format_name, "json, text or pretty", "text"));
            false
        }
    };
    let redact = match env::var("MUNARIUM_LOG_REDACT_TENANT").as_deref() {
        Ok("" | "false") | Err(env::VarError::NotPresent) => false,
        Ok("true") => true,
        _ => {
            warnings.push(("MUNARIUM_LOG_REDACT_TENANT", "true or false", "true"));
            true
        }
    };
    let tenants = if redact {
        Tenants::Redacted(
            hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new())
                .ok()
                .map(Arc::new),
        )
    } else {
        Tenants::Plain
    };
    let _ = TENANTS.set(tenants);
    let log = Log::new(json);
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .json()
        .with_writer(output::writer(&log))
        .event_format(crate::SqlxOptionLogFormat(log))
        .try_init();
    for (setting, accepted, fallback) in warnings {
        tracing::warn!(
            event.name = LOG_FALLBACK,
            setting,
            accepted,
            fallback,
            "invalid log setting, using fallback"
        );
    }
}
pub(crate) struct Log {
    json: bool,
    instance: String,
    tenants: Tenants,
}

impl Log {
    pub(crate) fn new(json: bool) -> Self {
        Self {
            json,
            tenants: TENANTS.get().cloned().unwrap_or(Tenants::Plain),
            instance: env::var("MUNARIUM_INSTANCE_ID")
                .ok()
                .filter(|id| !id.trim().is_empty())
                .unwrap_or_else(|| {
                    let mut id = [0; 16];
                    if SystemRandom::new().fill(&mut id).is_ok() {
                        hex::encode(id)
                    } else {
                        format!("pid-{}", std::process::id())
                    }
                }),
        }
    }
}

impl<S> FormatEvent<S, JsonFields> for Log
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, JsonFields>,
        mut out: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut raw = String::new();
        ctx.format_fields(Writer::new(&mut raw), event)?;
        let mut fields: Map<String, Value> = serde_json::from_str(&raw).map_err(|_| fmt::Error)?;
        let meta = event.metadata();
        let level = meta.level().as_str();
        let code = fields
            .remove("event.name")
            .unwrap_or_else(|| json!(runtime(meta.level())));
        let message = fields
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or(meta.target());
        let mut line = json!({
            "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "level": level, "service.name": SERVICE, "service.version": env!("CARGO_PKG_VERSION"),
            "service.instance.id": self.instance, "event.name": code, "message": message, "target": meta.target(),
        });
        if let Some(scope) = ctx.event_scope() {
            for span in scope.from_root() {
                let extensions = span.extensions();
                if let Some(formatted) = extensions.get::<FormattedFields<JsonFields>>() {
                    if let Ok(values) = serde_json::from_str::<Value>(formatted) {
                        for key in [
                            "request_id",
                            "tenant_id",
                            "method",
                            "path",
                            "trace_id",
                            "span_id",
                            "link.trace_id",
                        ] {
                            if let Some(v) = values.get(key) {
                                line[key] = v.clone();
                            }
                        }
                    }
                }
            }
        }
        for key in ["tenant", "tenant_id"] {
            if let Some(Value::String(id)) = fields.remove(key) {
                if let Some(value) = self.tenants.display(&id) {
                    line["tenant_id"] = Value::String(value);
                }
            }
        }
        for key in [
            "request_id",
            "error.code",
            "trace_id",
            "span_id",
            "link.trace_id",
        ] {
            if let Some(value) = fields.get(key) {
                line[key] = value.clone();
            }
        }
        if self.json {
            line["fields"] = Value::Object(fields);
            writeln!(out, "{line}")
        } else {
            write!(
                out,
                "{} {level} {} {}",
                line["timestamp"].as_str().unwrap_or_default(),
                code.as_str().unwrap_or_default(),
                line["message"].as_str().unwrap_or_default()
            )?;
            for key in [
                "request_id",
                "tenant_id",
                "method",
                "path",
                "trace_id",
                "span_id",
                "link.trace_id",
            ] {
                if let Some(value) = line.get(key) {
                    write!(out, " {key}={value}")?;
                }
            }
            for (key, value) in fields {
                if !matches!(
                    key.as_str(),
                    "message" | "request_id" | "trace_id" | "span_id" | "link.trace_id"
                ) {
                    write!(out, " {key}={value}")?;
                }
            }
            writeln!(out)
        }
    }
}

macro_rules! events {
    ($( $id:ident, $name:literal, $level:literal, $meaning:literal, $action:literal; )*) => {
        $(pub(crate) const $id: &str = $name;)*
        #[cfg(test)]
        #[test]
        fn telemetry_profile_event_catalog() {
            let mut table = String::from("<!-- SPDX-License-Identifier: Apache-2.0 -->\n# Server log events\n\nGenerated from the event definitions in the Server logging module. Match alerts on `event.name`. The runtime codes group other diagnostics by level.\n\n| Code | Level | Meaning | Action |\n|---|---|---|---|\n");
            $(table.push_str(concat!("| `", $name, "` | ", $level, " | ", $meaning, " | ", $action, " |\n"));)*
            assert_eq!(include_str!("../../../docs/log-events.md").replace("\r\n","\n"),table);
        }
    }
}

events! {
    LOG_LOSS, "server.logging.dropped", "WARN", "Log output resumed after lines were dropped.", "Check the log reader and munarium_log_dropped_lines_total on the ops listener.";
    LOG_FALLBACK, "server.configuration.log_fallback", "WARN", "A log setting is invalid.", "Check the named setting and its accepted values. Invalid tenant redaction enables hashing.";
    PROBLEM, "server.request.refused", "INFO", "A request returned a problem code.", "Use the request ID and error.code to find the relevant API guidance.";
    UNKNOWN_SETTING, "server.configuration.unknown", "WARN", "Server ignored an unknown setting.", "Check the spelling against the settings reference and restart.";
    AUDIT_DROP, "server.interaction.dropped", "WARN", "The interaction writer could not queue a record.", "Check the writer and database and review the dropped interaction counter.";
    AUDIT_WRITE, "server.interaction.write_failed", "WARN", "PostgreSQL did not confirm an interaction write.", "Check database health and audit continuity.";
    AUDIT_SHUTDOWN, "server.interaction.unconfirmed", "WARN", "Interaction writes were unconfirmed at shutdown.", "Check the shutdown grace period and database availability.";
    EXPANSION, "server.query.expansion_unavailable", "WARN", "Optional query expansion failed.", "Check the provider and its budget using error.code. The original query was used.";
    CERTIFICATION_SKIPPED, "server.certification.skipped", "WARN", "A certification candidate exceeded the answer size limit or the tenant reached its record limit.", "Check the named limit and the tenant's retained records. The caller received the ordinary answer.";
    RUNTIME_ERROR, "server.runtime.error", "ERROR", "A component reported a failure.", "Check the target and message for the affected component.";
    RUNTIME_WARN, "server.runtime.warn", "WARN", "A component reported a warning.", "Check the target and message for the affected component.";
    RUNTIME_INFO, "server.runtime.info", "INFO", "A component reported its status.", "Use for diagnosis only.";
    RUNTIME_DEBUG, "server.runtime.debug", "DEBUG", "A component reported diagnostic detail.", "Use for diagnosis only.";
    RUNTIME_TRACE, "server.runtime.trace", "TRACE", "A component reported a trace event.", "Use for diagnosis only.";
}

fn runtime(level: &tracing::Level) -> &'static str {
    match *level {
        tracing::Level::ERROR => RUNTIME_ERROR,
        tracing::Level::WARN => RUNTIME_WARN,
        tracing::Level::INFO => RUNTIME_INFO,
        tracing::Level::DEBUG => RUNTIME_DEBUG,
        tracing::Level::TRACE => RUNTIME_TRACE,
    }
}

#[cfg(test)]
use crate::telemetry_profile::profile;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io, sync::Mutex};

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Buffer {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn telemetry_profile_redaction_switch() {
        const TENANT: &str = "fictional-tenant-84";
        if env::var_os("PROFILE_TENANT_CHILD").is_some() {
            init();
            let _drain = output::Drain;
            tracing::info!(tenant = TENANT, "first");
            tracing::info!(tenant_id = TENANT, "second");
            return;
        }
        let capture = |redact: &str| {
            let mut cmd = std::process::Command::new(env::current_exe().unwrap());
            cmd.env_clear();
            if let Some(root) = env::var_os("SystemRoot") {
                cmd.env("SystemRoot", root);
            }
            let output = cmd
                .args(["telemetry_profile_redaction_switch", "--nocapture"])
                .env("PROFILE_TENANT_CHILD", "1")
                .env("MUNARIUM_LOG_FORMAT", "json")
                .env("MUNARIUM_LOG_REDACT_TENANT", redact)
                .output()
                .unwrap();
            assert!(output.status.success());
            let text = String::from_utf8(output.stdout).unwrap();
            assert_eq!(text.contains(TENANT), matches!(redact, "" | "false"));
            let ids: Vec<String> = text
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter_map(|line| line["tenant_id"].as_str().map(String::from))
                .collect();
            assert_eq!(ids.len(), 2);
            assert_eq!(ids[0], ids[1]);
            ids[0].clone()
        };
        assert_eq!(capture("false"), TENANT);
        assert_eq!(capture(""), TENANT);
        assert_eq!(capture("invalid").len(), 64);
        let hash = capture("true");
        assert_eq!(hash.len(), 64);
        assert_ne!(hash, capture("true"));
    }

    #[test]
    fn telemetry_profile_tenant_and_problem() {
        const TENANT: &str = "fictional-west-452";
        for json in [true, false] {
            for tenants in [
                Tenants::Plain,
                Tenants::Redacted(Some(Arc::new(hmac::Key::new(hmac::HMAC_SHA256, &[7; 32])))),
                Tenants::Redacted(None),
            ] {
                let buffer = Buffer::default();
                let writer = buffer.clone();
                let log = Log {
                    json,
                    instance: "fixture".into(),
                    tenants: tenants.clone(),
                };
                let expected = tenants.display(TENANT);
                if let Some(value) = &expected {
                    assert_eq!(Some(value.clone()), tenants.display(TENANT));
                    assert_ne!(expected, tenants.display("other"));
                    if matches!(tenants, Tenants::Redacted(_)) {
                        assert_eq!(value.len(), 64);
                        assert_ne!(
                            expected,
                            Tenants::Redacted(Some(Arc::new(hmac::Key::new(
                                hmac::HMAC_SHA256,
                                &[8; 32]
                            ))))
                            .display(TENANT)
                        );
                    }
                }
                let subscriber = tracing_subscriber::fmt()
                    .json()
                    .event_format(log)
                    .with_writer(move || writer.clone())
                    .finish();
                let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
                tracing::subscriber::with_default(subscriber, || {
                    let span = tracing::info_span!(
                        "fixture",
                        request_id = "req-123",
                        tenant_id = expected.as_deref()
                    );
                    let _guard = span.enter();
                    tracing::info!(
                        event.name = PROBLEM,
                        error.code = "not-found",
                        tenant = TENANT,
                        tenant_id = TENANT,
                        "refusal"
                    );
                });
                let output = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
                assert_eq!(output.lines().count(), 1);
                assert_eq!(output.contains(TENANT), matches!(tenants, Tenants::Plain));
                assert!(
                    output.contains("req-123")
                        && output.contains("not-found")
                        && output.contains(PROBLEM)
                );
                if let Some(ref value) = expected {
                    assert!(output.contains(value));
                }
                if json {
                    let line: Value = serde_json::from_str(&output).unwrap();
                    if let Some(id) = expected.as_deref() {
                        profile::verify(
                            "server",
                            "request_fields",
                            &[
                                (
                                    "log.redact",
                                    output.contains(TENANT) == matches!(tenants, Tenants::Plain),
                                ),
                                ("log.tenant", line["tenant_id"] == id),
                                ("log.error", line["error.code"] == "not-found"),
                            ],
                        );
                    }
                    assert_eq!(line["tenant_id"], json!(expected));
                    assert_eq!(line["error.code"], "not-found");
                    assert_eq!(line["request_id"], "req-123");
                    assert_eq!(line["event.name"], PROBLEM);
                }
            }
        }
    }
}
