// SPDX-License-Identifier: Apache-2.0
//! Server environment setting metadata and scalar parsers.

mod catalog;
mod environment_names;
pub(crate) mod limits;

pub(crate) use environment_names::warn_unknown;

pub(crate) use catalog::*;

use std::{env, fmt, str::FromStr};

pub(crate) const UNSET: &str = "unset";

/// The address of PostgreSQL itself, for the work that needs it: migrations,
/// maintenance and everything that only the owner of the tables may do.
pub(crate) fn direct_database_url() -> Option<String> {
    Some(DATABASE_DIRECT_URL.text()).filter(|url| url != UNSET && !url.trim().is_empty())
}

/// Whether a connection pooler stands between Server and PostgreSQL, which it
/// does if the direct address leads to another endpoint than `url`, the address
/// for requests. With the same host or socket, port and database there is none,
/// and only the role differs.
pub(crate) fn through_pooler(url: &str, direct: &str) -> bool {
    match (endpoint(url), endpoint(direct)) {
        (Some(url), Some(direct)) => url != direct,
        _ => true,
    }
}

/// Where a connection URI leads, as sqlx reads it.
fn endpoint(url: &str) -> Option<(String, u16, String)> {
    let options: sqlx::postgres::PgConnectOptions = url.parse().ok()?;
    let place = match options.get_socket() {
        Some(socket) => socket.to_string_lossy().into_owned(),
        None if options.get_host().starts_with('/') => options.get_host().to_owned(),
        // An IPv6 address has brackets in a URI and none in a parameter.
        None => options
            .get_host()
            .trim_matches(['[', ']'])
            .to_ascii_lowercase(),
    };
    // Without a database, PostgreSQL takes the one named like the role.
    let database = options
        .get_database()
        .unwrap_or_else(|| options.get_username());
    Some((place, options.get_port(), database.to_owned()))
}

#[cfg(test)]
mod endpoint_tests {
    use super::through_pooler;

    #[test]
    fn only_another_host_port_or_database_means_a_pooler() {
        let url = "postgres://app:a@db.example:5432/lake";
        for same in [
            "postgres://owner:o@db.example:5432/lake",
            "postgresql://owner@DB.example/lake?sslmode=require",
            "postgres://owner@ignored:1/other?dbname=lake&port=5432&host=db.example",
        ] {
            assert!(!through_pooler(url, same), "{same}");
        }
        for other in [
            "postgres://owner@pooler.example:5432/lake",
            "postgres://owner@db.example:6432/lake",
            "postgres://owner@db.example:5432/other",
            // The database named like the owner.
            "postgres://owner@db.example:5432",
            "not a connection URI",
        ] {
            assert!(through_pooler(url, other), "{other}");
        }
        for (url, direct, pooler) in [
            ("postgres://app@db/app", "postgres://app@db", false),
            ("postgres://app@db", "postgres://owner@db", true),
            (
                "postgres://app@%2Frun%2Fpg/lake",
                "postgres://owner@localhost/lake?host=/run/pg",
                false,
            ),
            (
                "postgres://app@%2Frun%2Fpg/lake",
                "postgres://owner@localhost/lake",
                true,
            ),
            (
                "postgres://app@[::1]/lake",
                "postgres://owner@localhost/lake?host=::1",
                false,
            ),
        ] {
            assert_eq!(through_pooler(url, direct), pooler, "{url} {direct}");
        }
    }
}

pub(crate) fn console_groups() -> impl Iterator<Item = (&'static str, &'static [Spec])> {
    GROUPS
        .iter()
        .filter_map(|&(group, entries, visible)| visible.then_some((group, entries)))
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Address,
    Boolean,
    Bytes,
    Choice,
    ConnectionString,
    CountOrOff,
    Credential,
    CredentialReference,
    Directory,
    File,
    List,
    Milliseconds,
    Percent,
    Seconds,
    Text,
    TokenList,
    UnsignedInteger,
    Url,
}

impl Kind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Address => "address",
            Self::Boolean => "boolean",
            Self::Bytes => "bytes",
            Self::Choice => "choice",
            Self::ConnectionString => "connection string",
            Self::CountOrOff => "count or off",
            Self::Credential => "credential",
            Self::CredentialReference => "credential reference",
            Self::Directory => "directory path",
            Self::File => "file path",
            Self::List => "list",
            Self::Milliseconds => "milliseconds",
            Self::Percent => "percentage",
            Self::Seconds => "seconds",
            Self::Text => "text",
            Self::TokenList => "token list",
            Self::UnsignedInteger => "unsigned integer",
            Self::Url => "URL",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Display {
    Value,
    Url,
    File,
    Directory,
    Secret,
    Reference,
}

#[derive(Clone, Copy)]
pub(crate) struct Spec {
    pub key: &'static str,
    pub name: &'static str,
    pub kind: Kind,
    pub default: &'static str,
    pub console_default: &'static str,
    pub display: Display,
    pub restart_required: bool,
    pub description: &'static str,
}

impl Spec {
    pub(crate) fn text(self) -> String {
        self.text_or(self.default)
    }

    pub(crate) fn text_or(self, default: &str) -> String {
        env::var(self.name).unwrap_or_else(|_| default.to_owned())
    }

    pub(crate) const fn secret_label(self) -> &'static str {
        match self.display {
            Display::Secret => "yes",
            Display::Reference => "reference",
            Display::File
                if matches!(
                    self.key.as_bytes(),
                    b"TLS_KEY_FILE"
                        | b"STATIC_TOKEN_FILE"
                        | b"TOKEN_SECRET_FILE"
                        | b"COMPUTE_KEY_FILE"
                        | b"ARTIFACT_VERIFIER_KEY_FILE"
                ) =>
            {
                "file contents"
            }
            _ => "no",
        }
    }
}

fn escape_markdown_cell(text: &str) -> String {
    text.replace('|', "\\|")
}

/// Renders the complete, deterministic Server settings reference in Markdown
/// from the static registry metadata without reading process environment values.
pub(crate) fn render_reference() -> String {
    use fmt::Write as _;

    let mut out = String::from(
        "# Server settings\n\
         \n\
         Generated from the Server settings registry (`server/src/munarium-server/src/settings/catalog.rs`) \
         and checked by `docs_coverage` (`cargo test --locked -p munarium-server docs_coverage`). Do not edit by hand.\n\
         \n\
         Run this command from `server/` to regenerate the page as UTF-8.\n\
         \n\
         ```console\n\
         cargo run --locked -q -p munarium-server -- settings-reference docs/reference/settings.md\n\
         ```\n\
         \n\
         - **Default** shows the runtime default when the variable is absent.\n\
         - **Secret** identifies sensitive material. `yes` (value is never logged or displayed), \
         `reference` (names an environment variable or `file:<path>` that resolves to a secret), `file contents` \
         (path to a file whose contents are secret and never displayed), or `no`.\n\
         - **Restart** indicates whether changes require restarting the Server process.\n\
         - Startup recognizes `MUNARIUM_SECRET_<NAME>` as a provider credential namespace. Use a nonempty name \
         after the prefix when referencing a custom credential from a provider configuration. An empty suffix or \
         an unrecognized prefix still warns. A `*_REF` setting can name an environment variable or `file:<path>`.\n\
         \n\
         At startup, Server logs unfamiliar `MUNARIUM_*` environment names at warning level and continues starting. \
         The warning contains only the variable name. Known names used by the rest of the suite are recognized too.\n",
    );

    for &(group, entries, _) in GROUPS {
        let _ = write!(
            out,
            "\n## {group}\n\n\
             | Setting | Type | Default | Secret | Restart | Description |\n\
             |---|---|---|---|---|---|\n"
        );
        for spec in entries {
            let restart = if spec.restart_required { "yes" } else { "no" };
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} |",
                spec.name,
                spec.kind.as_str(),
                escape_markdown_cell(spec.default),
                spec.secret_label(),
                restart,
                escape_markdown_cell(spec.description),
            );
        }
    }

    out.push_str(
        "\n## Limits\n\n\
         `GET /v1/limits` and the **Limits** page of the console show the values in use. \
         The [REST guide](../api/rest.md#server-limits) explains them. **Outside the range** says what \
         happens to another value. A limit marked `until 1.8` still answers in this release, and \
         [Server 1.8 refuses it](../api/rest.md#requests-that-server-18-refuses).\n\n\
         | Limit | Unit | Minimum | Default | Maximum | Outside the range | Set by | Description |\n\
         |---|---|---|---|---|---|---|---|\n",
    );
    for limit in munarium_limits::Limit::ALL {
        let d = limit.definition();
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | {} | {} | {} | {} |",
            d.name,
            d.unit,
            d.minimum,
            limit
                .fallback()
                .map_or_else(|| "none".into(), |n| n.to_string()),
            d.maximum.map_or_else(|| "none".into(), |n| n.to_string()),
            limit.out_of_range().text().replace('_', " "),
            d.scope.owner(),
            escape_markdown_cell(d.description),
        );
    }

    out
}

pub(crate) struct Setting<T> {
    spec: Spec,
    parse: fn(Spec, &str) -> Result<T, String>,
}

impl<T> Setting<T> {
    pub(crate) fn read(&self) -> Result<T, String> {
        (self.parse)(self.spec, &self.spec.text())
    }

    /// For a default that is worked out later, with the value until then.
    pub(crate) fn read_or(&self, default: &str) -> Result<T, String> {
        (self.parse)(self.spec, &self.spec.text_or(default))
    }
}

/// Also for a choice whose error names the values.
fn parse_number<T: FromStr>(spec: Spec, input: &str) -> Result<T, String>
where
    T::Err: fmt::Display,
{
    input
        .parse()
        .map_err(|error| format!("{}: {error}", spec.name))
}

fn parse_percent(spec: Spec, input: &str) -> Result<f64, String> {
    input
        .parse()
        .ok()
        .filter(|percent| (0.0..=100.0).contains(percent))
        .ok_or_else(|| format!("{} must be a number from 0 to 100", spec.name))
}

fn bool_value(input: &str) -> Option<bool> {
    match input {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn parse_bool(spec: Spec, input: &str) -> Result<bool, String> {
    bool_value(input).ok_or_else(|| format!("{} must be true|false, got '{input}'", spec.name))
}

fn parse_diagnostics_bool(spec: Spec, input: &str) -> Result<bool, String> {
    bool_value(input).ok_or_else(|| format!("{} must be true|false", spec.name))
}

pub(crate) mod values {
    use super::{
        catalog, parse_bool, parse_diagnostics_bool, parse_number, parse_percent, Setting,
    };

    macro_rules! numbers {
        ($($name:ident: $ty:ty),+ $(,)?) => {
            $(pub(crate) const $name: Setting<$ty> = Setting {
                spec: catalog::$name,
                parse: parse_number,
            };)+
        };
    }

    numbers! {
        BULK_SESSION_DOCUMENTS: u64,
        ANSWER_MAX_SOURCES: u64,
        ANSWER_MAX_SOURCE_BYTES: u64,
        ANSWER_MAX_CITATIONS: u64,
        ANSWER_MAX_BYTES: u64,
        CERTIFIED_MAX_RECORDS: usize,
        CURATION_MAX_RECORDS: usize,
        CURATION_MAX_TEXT_BYTES: usize,
        CURATION_MAX_RECORD_BYTES: usize,
        DATASTORE_REMOVALS: std::num::NonZeroUsize,
        DB_MAX_CONNS: u32,
        DOCUMENT_BYTES: u64,
        DOCINTEL_MAX_BYTES: usize,
        DOCINTEL_TIMEOUT_SECS: u64,
        EVALUATION_MAX_QUESTIONS: u64,
        EVALUATION_PARALLEL: u64,
        EVIDENCE_PURGE_INTERVAL_SECS: u64,
        IDEMPOTENCY_TTL_SECS: u64,
        INTERACTION_BODY_MAX: usize,
        REPORT_AUDIT_BYTES: usize,
        REQUEST_IDLE_SECS: u64,
        MAX_CONCURRENCY: usize,
        METADATA_FILTER_MAX_VALUES: usize,
        METADATA_FILTER_MAX_VALUE_BYTES: usize,
        REGISTRY_TTL_SECS: u64,
        REPLICA_COUNT: u32,
        SESSION_IDLE_TTL_SECS: u64,
        SHUTDOWN_DELAY_SECS: u64,
        SHUTDOWN_GRACE_SECS: u64,
        TOKEN_TTL_SECS: u64,
    }

    pub(crate) const GATE_READS: Setting<munarium_store_pg::gate_reads::GateReads> = Setting {
        spec: catalog::GATE_READS,
        parse: parse_number,
    };
    pub(crate) const CLAIM_PARTS: Setting<std::num::NonZeroU16> = Setting {
        spec: catalog::CLAIM_PARTS,
        parse: parse_number,
    };
    pub(crate) const VOCABULARY_CHANGE_PERCENT: Setting<f64> = Setting {
        spec: catalog::VOCABULARY_CHANGE_PERCENT,
        parse: parse_percent,
    };
    pub(crate) const SESSION_TURN_RANGE: Setting<munarium_store_pg::session_ranges::Width> =
        Setting {
            spec: catalog::SESSION_TURN_RANGE,
            parse: parse_number,
        };
    pub(crate) const REQUIRE_UID: Setting<bool> = Setting {
        spec: catalog::REQUIRE_UID,
        parse: parse_bool,
    };
    pub(crate) const TOKEN_REVOCATION_CHECK: Setting<bool> = Setting {
        spec: catalog::TOKEN_REVOCATION_CHECK,
        parse: parse_bool,
    };
    pub(crate) const MANAGED_PROVIDER_DIAGNOSTICS: Setting<bool> = Setting {
        spec: catalog::MANAGED_PROVIDER_DIAGNOSTICS,
        parse: parse_diagnostics_bool,
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn rendered_reference_covers_every_registry_entry_in_order() {
        assert_eq!(catalog::COMPUTE_KEY_FILE.secret_label(), "file contents");
        let markdown = render_reference();
        assert!(markdown.starts_with("# Server settings\n"));
        let mut seen = BTreeSet::new();
        let mut cursor = 0usize;
        for &(group, entries, _) in GROUPS {
            let heading = format!("\n## {group}\n");
            let group_pos = markdown[cursor..]
                .find(&heading)
                .unwrap_or_else(|| panic!("missing group heading {group}"));
            cursor += group_pos + heading.len();
            for spec in entries {
                assert!(seen.insert(spec.name), "duplicate setting {}", spec.name);
                assert!(
                    !spec.description.trim().is_empty(),
                    "empty description for {}",
                    spec.name
                );
                let token = format!("| `{}` | {} |", spec.name, spec.kind.as_str());
                let pos = markdown[cursor..]
                    .find(&token)
                    .unwrap_or_else(|| panic!("missing row for {}", spec.name));
                cursor += pos + token.len();
            }
        }
        let rows = markdown
            .lines()
            .filter(|line| line.starts_with("| `MUNARIUM_"));
        assert_eq!(rows.count(), seen.len());
    }
}
