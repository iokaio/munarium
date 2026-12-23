// SPDX-License-Identifier: Apache-2.0
//! Rust client for Matrix's own REST API.
//!
//! Used by `mxctl` and by `conformance --http`, which is the point: the
//! scenarios are written once and run in-process or over the wire, so a
//! scenario is never written twice and the two modes cannot drift.

#![forbid(unsafe_code)]

use munarium_matrix_types::dto::*;

pub mod folder;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("transport: {0}")]
    Transport(String),
    /// The server answered with problem+json. The slug is the stable identity;
    /// never key on the English title.
    #[error("{}: {}", .0.slug(), .0.detail)]
    Problem(Box<Problem>),
    #[error("unexpected response: {0}")]
    Malformed(String),
}

pub type Result<T> = std::result::Result<T, ClientError>;

fn query_document_name(name: &str) -> Result<&str> {
    if name.is_empty()
        || name.len() > 140
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
        || name == "."
        || name == ".."
    {
        return Err(ClientError::Malformed("invalid query-document name".into()));
    }
    Ok(name)
}

/// Is this failure "there is no metric view by that name", so a data view is
/// worth trying?
///
/// Keyed on the STATUS and the refusal code, not on substrings of the
/// rendered message. The old test — `to_string().contains("404")` — matched
/// nothing that actually happens: `/v1/metricviews/{name}/verify` loads
/// through the runtime, which turns a registry miss into
/// `Refusal::not_covered`, and that is **422**. So the data-view fallback was
/// unreachable, and `verify_view` on a native data view reported "no
/// MetricView named 'x' is registered" instead of verifying it. A
/// `metric_view_changed` 422 is deliberately NOT matched: that is a real
/// answer about a view that exists, and retrying it as something else would
/// replace a precise refusal with a wrong one.
fn no_such_view(e: &ClientError) -> bool {
    let ClientError::Problem(p) = e else {
        return false;
    };
    if p.status == 404 {
        return true;
    }
    p.status == 422
        && p.refusal
            .as_ref()
            .and_then(|r| r.get("code"))
            .and_then(|c| c.as_str())
            == Some("not_covered")
}

/// Filters for [`MatrixClient::jobs`]. Every field is optional.
#[derive(Debug, Clone, Copy, Default)]
pub struct JobFilter<'a> {
    /// `sync` or `reconcile`.
    pub queue: Option<&'a str>,
    /// `sync`, `document`, `query-document` or `mapping`.
    pub kind: Option<&'a str>,
    /// `queued`, `running`, `done`, `failed` or `refused`.
    pub state: Option<&'a str>,
    /// A source, document source, query document or mapping name.
    pub source: Option<&'a str>,
    pub cursor: Option<&'a str>,
    /// 1 to 200; default 50.
    pub limit: Option<u16>,
}

/// Filters for [`MatrixClient::journal_page`]. Every field is optional.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct JournalFilter<'a> {
    pub limit: Option<usize>,
    pub kind: Option<&'a str>,
    pub source: Option<&'a str>,
    pub refusals: Option<bool>,
    /// Inclusive RFC 3339 lower bound.
    pub from: Option<&'a str>,
    /// Inclusive RFC 3339 upper bound.
    pub to: Option<&'a str>,
    /// Exact asset reference as recorded in the journal.
    pub asset: Option<&'a str>,
    pub request_id: Option<&'a str>,
    /// The previous page's `next_before`, with the same filters.
    pub cursor: Option<&'a str>,
}

pub struct MatrixClient {
    base_url: String,
    token: Option<String>,
    http: reqwest::Client,
}

impl std::fmt::Debug for MatrixClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatrixClient")
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl MatrixClient {
    pub fn new(base_url: &str, token: Option<&str>) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.map(String::from),
            http: Self::http_builder().build().expect("default HTTP client"),
        }
    }

    /// Trust the PEM certificates in this file in addition to the built-in
    /// public roots. TLS still verifies the chain and the URL's host name.
    pub fn with_ca_bundle_file(
        base_url: &str,
        token: Option<&str>,
        path: impl AsRef<std::path::Path>,
    ) -> Result<Self> {
        let pem = std::fs::read(path)
            .map_err(|error| ClientError::Transport(format!("CA bundle: {error}")))?;
        let certificates = reqwest::Certificate::from_pem_bundle(&pem)
            .map_err(|error| ClientError::Transport(format!("CA bundle: {error}")))?;
        if certificates.is_empty() {
            return Err(ClientError::Transport(
                "CA bundle contains no PEM certificates".into(),
            ));
        }
        let mut builder = Self::http_builder();
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
        let http = builder
            .build()
            .map_err(|error| ClientError::Transport(format!("CA bundle: {error}")))?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.map(String::from),
            http,
        })
    }

    fn http_builder() -> reqwest::ClientBuilder {
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.url().scheme() == "http"
                && attempt.previous().iter().any(|url| url.scheme() == "https")
            {
                return attempt.error("HTTPS to HTTP redirect");
            }
            reqwest::redirect::Policy::default().redirect(attempt)
        }))
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let r = self
            .http
            .request(method, format!("{}{}", self.base_url, path));
        match &self.token {
            Some(t) => r.bearer_auth(t),
            None => r,
        }
    }

    async fn send<T: serde::de::DeserializeOwned>(req: reqwest::RequestBuilder) -> Result<T> {
        let resp = req
            .send()
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        if !status.is_success() {
            return Err(match serde_json::from_str::<Problem>(&text) {
                Ok(p) => ClientError::Problem(Box::new(p)),
                Err(_) => ClientError::Malformed(format!("{status}: {text:.300}")),
            });
        }
        serde_json::from_str(&text).map_err(|e| ClientError::Malformed(format!("{e}: {text:.300}")))
    }

    pub async fn version(&self) -> Result<VersionResponse> {
        Self::send(self.req(reqwest::Method::GET, "/version")).await
    }

    pub async fn healthz(&self) -> Result<bool> {
        let v: serde_json::Value = Self::send(self.req(reqwest::Method::GET, "/healthz")).await?;
        Ok(v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false))
    }

    pub async fn readyz(&self) -> Result<serde_json::Value> {
        Self::send(self.req(reqwest::Method::GET, "/readyz")).await
    }

    pub async fn apply(&self, yaml: &str) -> Result<ApplyResponse> {
        self.apply_with_request_id(yaml, None).await
    }

    /// Apply through the API with an optional journal correlation ID.
    pub async fn apply_with_request_id(
        &self,
        yaml: &str,
        request_id: Option<&str>,
    ) -> Result<ApplyResponse> {
        let mut request = self
            .req(reqwest::Method::POST, "/v1/assets")
            .header("content-type", "text/yaml")
            .body(yaml.to_string());
        if let Some(id) = request_id {
            request = request.header("x-munarium-request-id", id);
        }
        Self::send(request).await
    }

    pub async fn validate(&self, yaml: &str) -> Result<ValidateResponse> {
        Self::send(
            self.req(reqwest::Method::POST, "/v1/assets/validate")
                .header("content-type", "text/yaml")
                .body(yaml.to_string()),
        )
        .await
    }

    pub async fn list(&self, kind_path: &str, all_versions: bool) -> Result<AssetListResponse> {
        let path = format!(
            "/v1/{kind_path}{}",
            if all_versions {
                "?all_versions=true"
            } else {
                ""
            }
        );
        Self::send(self.req(reqwest::Method::GET, &path)).await
    }

    /// The applied YAML back, verbatim.
    pub async fn get_yaml(&self, kind_path: &str, name: &str) -> Result<String> {
        let resp = self
            .req(reqwest::Method::GET, &format!("/v1/{kind_path}/{name}"))
            .send()
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        if !status.is_success() {
            return Err(match serde_json::from_str::<Problem>(&text) {
                Ok(p) => ClientError::Problem(Box::new(p)),
                Err(_) => ClientError::Malformed(format!("{status}: {text:.200}")),
            });
        }
        Ok(text)
    }

    /// Run a contract's verified questions.
    ///
    /// The HTTP call succeeds even when questions fail — a failed question is a
    /// result, not a transport error — so the caller inspects `failed`. Only a
    /// contract that could not be run at all comes back as `Err`.
    pub async fn verify(&self, contract: &str) -> Result<VerifyResponse> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/contracts/{contract}/verify"),
        ))
        .await
    }

    /// Run a metric view's verified questions under the definition the source
    /// reports now, and record that definition's fingerprint.
    pub async fn verify_view(&self, view: &str) -> Result<VerifyResponse> {
        // A metric view first; a native data view when there is none by that
        // name. Any other failure is reported as it came.
        match self.verify_metric_view(view).await {
            Ok(r) => Ok(r),
            Err(e) if no_such_view(&e) => self.verify_data_view(view).await,
            Err(e) => Err(e),
        }
    }

    pub async fn verify_metric_view(&self, view: &str) -> Result<VerifyResponse> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/metricviews/{view}/verify"),
        ))
        .await
    }

    pub async fn verify_data_view(&self, view: &str) -> Result<VerifyResponse> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/dataviews/{view}/verify"),
        ))
        .await
    }

    /// Enqueue a sync run, one job per authorization class.
    pub async fn sync(&self, source: &str) -> Result<JobAccepted> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/datasources/{source}/sync"),
        ))
        .await
    }

    pub async fn sync_documents(&self, source: &str) -> Result<JobAccepted> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/document-sources/{source}/sync"),
        ))
        .await
    }

    /// Apply a typed query-document asset through the normal asset registry.
    pub async fn apply_query_document(
        &self,
        document: &munarium_matrix_types::QueryDocumentDoc,
    ) -> Result<ApplyResponse> {
        let yaml_compatible_json =
            serde_json::to_string(document).map_err(|e| ClientError::Malformed(e.to_string()))?;
        self.apply(&yaml_compatible_json).await
    }

    pub async fn run_query_document(&self, name: &str, slice: &str) -> Result<JobAccepted> {
        let name = query_document_name(name)?;
        Self::send(
            self.req(
                reqwest::Method::POST,
                &format!("/v1/query-documents/{name}/runs"),
            )
            .json(&serde_json::json!({"slice": slice})),
        )
        .await
    }

    pub async fn query_document_slices(&self, name: &str) -> Result<QueryDocumentSlices> {
        let name = query_document_name(name)?;
        Self::send(self.req(
            reqwest::Method::GET,
            &format!("/v1/query-documents/{name}/slices"),
        ))
        .await
    }

    pub async fn document_denials(
        &self,
        after: Option<&str>,
        limit: u16,
    ) -> Result<PendingDocumentDenials> {
        let mut request = self
            .req(reqwest::Method::GET, "/v1/document-denials")
            .query(&[("limit", limit)]);
        if let Some(after) = after {
            request = request.query(&[("after", after)]);
        }
        Self::send(request).await
    }

    /// List skipped source items with a management credential.
    pub async fn document_skips(
        &self,
        source: &str,
        after: Option<&str>,
        limit: u16,
    ) -> Result<DocumentSkipPage> {
        let mut request = self
            .req(
                reqwest::Method::GET,
                &format!("/v1/document-sources/{source}/skips"),
            )
            .query(&[("limit", limit)]);
        if let Some(after) = after {
            request = request.query(&[("after", after)]);
        }
        Self::send(request).await
    }

    /// Read the last committed upload for a source item.
    pub async fn document_status(
        &self,
        source: &str,
        item_id: &str,
    ) -> Result<DocumentSourceItemStatus> {
        Self::send(
            self.req(
                reqwest::Method::GET,
                &format!("/v1/document-sources/{source}/status"),
            )
            .query(&[("itemId", item_id)]),
        )
        .await
    }

    pub async fn reset_document_pass(&self, source: &str) -> Result<serde_json::Value> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/document-sources/{source}/reset-pass"),
        ))
        .await
    }

    pub async fn acknowledge_document_denial(&self, id: &str) -> Result<serde_json::Value> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/document-denials/{id}/acknowledge"),
        ))
        .await
    }

    pub async fn promotion_status(&self, mapping: &str) -> Result<PromotionStatus> {
        Self::send(self.req(
            reqwest::Method::GET,
            &format!("/v1/mappings/{mapping}/promotion"),
        ))
        .await
    }

    /// The promotion gates over time — the monitoring surface for the
    /// thresholds (Q8: 0.95 confirmed *with monitoring*).
    pub async fn gate_history(&self, mapping: &str, limit: Option<i64>) -> Result<GateHistory> {
        let q = limit.map(|n| format!("?limit={n}")).unwrap_or_default();
        Self::send(self.req(
            reqwest::Method::GET,
            &format!("/v1/mappings/{mapping}/gate-history{q}"),
        ))
        .await
    }

    pub async fn promote(
        &self,
        mapping: &str,
        decision_id: &str,
        reason: Option<&str>,
    ) -> Result<PromotionStatus> {
        Self::send(
            self.req(
                reqwest::Method::POST,
                &format!("/v1/mappings/{mapping}/promote"),
            )
            .json(&PromoteRequest {
                decision_id: decision_id.to_string(),
                expected_run: None,
                actor: None,
                reason: reason.map(str::to_string),
            }),
        )
        .await
    }

    pub async fn demote(&self, mapping: &str, decision_id: &str) -> Result<PromotionStatus> {
        Self::send(
            self.req(
                reqwest::Method::POST,
                &format!("/v1/mappings/{mapping}/demote"),
            )
            .json(&DecisionRequest {
                decision_id: decision_id.to_string(),
                reason: None,
                expected_promotion: None,
            }),
        )
        .await
    }

    pub async fn rollback(&self, mapping: &str, decision_id: &str) -> Result<RollbackResponse> {
        Self::send(
            self.req(
                reqwest::Method::POST,
                &format!("/v1/mappings/{mapping}/rollback"),
            )
            .json(&DecisionRequest {
                decision_id: decision_id.to_string(),
                reason: None,
                expected_promotion: None,
            }),
        )
        .await
    }

    /// Enqueue a reconcile pass.
    pub async fn reconcile(&self, mapping: &str) -> Result<JobAccepted> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/mappings/{mapping}/run"),
        ))
        .await
    }

    pub async fn journal(&self, limit: usize) -> Result<JournalListResponse> {
        self.journal_filtered(limit, None, None, false).await
    }

    pub async fn journal_filtered(
        &self,
        limit: usize,
        kind: Option<&str>,
        source: Option<&str>,
        refusals: bool,
    ) -> Result<JournalListResponse> {
        self.journal_page(&JournalFilter {
            limit: Some(limit),
            kind,
            source,
            refusals: refusals.then_some(true),
            ..Default::default()
        })
        .await
    }

    /// What Matrix resolved for this client's credentials: tenant, roles and
    /// the journal actor. A description, not an authorization.
    pub async fn whoami(&self) -> Result<WhoAmIResponse> {
        Self::send(self.req(reqwest::Method::GET, "/v1/whoami")).await
    }

    // -- management reads (1.6.0, mgmt role) ---------------------------------

    /// Job counts by queue and state.
    pub async fn report_queues(&self) -> Result<QueueReport> {
        Self::send(self.req(reqwest::Method::GET, "/v1/reports/queues")).await
    }

    /// Journal rows by kind over the last `hours` (1 to 720; default 24).
    pub async fn report_activity(&self, hours: Option<u16>) -> Result<ActivityReport> {
        Self::send(Self::hours(
            self.req(reqwest::Method::GET, "/v1/reports/activity"),
            hours,
        ))
        .await
    }

    /// Refusals by code over the last `hours` (1 to 720; default 24).
    pub async fn report_refusals(&self, hours: Option<u16>) -> Result<RefusalReport> {
        Self::send(Self::hours(
            self.req(reqwest::Method::GET, "/v1/reports/refusals"),
            hours,
        ))
        .await
    }

    /// The budget ledger for the current hour window.
    pub async fn report_budgets(&self) -> Result<BudgetReport> {
        Self::send(self.req(reqwest::Method::GET, "/v1/reports/budgets")).await
    }

    /// Recent sync runs, optionally for one source.
    pub async fn report_sync_runs(
        &self,
        source: Option<&str>,
        limit: Option<u16>,
    ) -> Result<SyncRunsReport> {
        let mut request = self.req(reqwest::Method::GET, "/v1/reports/sync-runs");
        if let Some(source) = source {
            request = request.query(&[("source", source)]);
        }
        if let Some(limit) = limit {
            request = request.query(&[("limit", limit)]);
        }
        Self::send(request).await
    }

    /// Stored sync checkpoints, optionally for one source.
    pub async fn report_checkpoints(&self, source: Option<&str>) -> Result<CheckpointsReport> {
        let mut request = self.req(reqwest::Method::GET, "/v1/reports/checkpoints");
        if let Some(source) = source {
            request = request.query(&[("source", source)]);
        }
        Self::send(request).await
    }

    /// The latest verification per contract, metric view and data view.
    pub async fn report_verifications(&self) -> Result<VerificationsReport> {
        Self::send(self.req(reqwest::Method::GET, "/v1/reports/verifications")).await
    }

    /// Assets applied in place from an operator console and not since.
    pub async fn report_drift(&self) -> Result<DriftReport> {
        Self::send(self.req(reqwest::Method::GET, "/v1/reports/drift")).await
    }

    /// One page of jobs. Pass the previous page's `next_cursor` as
    /// `filter.cursor` for the next.
    pub async fn jobs(&self, filter: &JobFilter<'_>) -> Result<JobListResponse> {
        let mut request = self.req(reqwest::Method::GET, "/v1/jobs");
        for (key, value) in [
            ("queue", filter.queue),
            ("kind", filter.kind),
            ("state", filter.state),
            ("source", filter.source),
            ("cursor", filter.cursor),
        ] {
            if let Some(value) = value {
                request = request.query(&[(key, value)]);
            }
        }
        if let Some(limit) = filter.limit {
            request = request.query(&[("limit", limit)]);
        }
        Self::send(request).await
    }

    /// One job by id.
    pub async fn job(&self, id: &str) -> Result<JobRow> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(ClientError::Malformed(format!("invalid job id '{id}'")));
        }
        Self::send(self.req(reqwest::Method::GET, &format!("/v1/jobs/{id}"))).await
    }

    /// Every setting this Matrix runs with; secrets as present or absent.
    pub async fn config_effective(&self) -> Result<EffectiveConfigResponse> {
        Self::send(self.req(reqwest::Method::GET, "/v1/config/effective")).await
    }

    fn hours(request: reqwest::RequestBuilder, hours: Option<u16>) -> reqwest::RequestBuilder {
        match hours {
            Some(h) => request.query(&[("hours", h)]),
            None => request,
        }
    }

    /// A page of the authenticated tenant's journal (mgmt token).
    pub async fn journal_page(&self, filters: &JournalFilter<'_>) -> Result<JournalListResponse> {
        Self::send(self.req(reqwest::Method::GET, "/v1/journal").query(filters)).await
    }

    pub async fn healthdata(&self) -> Result<HealthDataResponse> {
        Self::send(self.req(reqwest::Method::GET, "/healthdata")).await
    }

    // -- the query plane -----------------------------------------------------
    //
    // Absent until 2026-08-30, which made this client a registry-and-operations
    // client wearing the name of an API client. `mxctl` and the conformance
    // crate reached `execute` with a hand-rolled `reqwest` call each, so the
    // one surface a customer actually calls was the one surface not covered —
    // and §21's "the Matrix Rust client covers Matrix's API" was not true.

    /// `POST /v1/{kind}/{name}/execute` — run a contract, a metric view or a
    /// native data view.
    ///
    /// One method for all three because the SERVICE has one handler for all
    /// three: the intent's `kind` selects the path, and the route segment only
    /// says which asset registry to look in. A client with three near-identical
    /// methods would imply a distinction the service does not draw.
    ///
    /// A refusal arrives as `Err(ClientError::Problem)`, exactly as it does
    /// over gRPC as a `Refusal` message: the transport differs, the answer does
    /// not.
    pub async fn execute(
        &self,
        kind: AssetRoute,
        name: &str,
        intent: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        Self::send(
            self.req(
                reqwest::Method::POST,
                &format!("/v1/{}/{name}/execute", kind.segment()),
            )
            .json(intent),
        )
        .await
    }

    // -- sources -------------------------------------------------------------

    /// `POST /v1/datasources/{name}/probe` — reachable, right now?
    ///
    /// A refusal is an ANSWER here rather than an error: `reachable: false`
    /// with a typed reason is what was asked for, so this returns `Ok` for an
    /// unreachable source and `Err` only when the call itself could not be
    /// made.
    pub async fn probe(&self, source: &str) -> Result<ProbeResponse> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/datasources/{source}/probe"),
        ))
        .await
    }

    /// `POST /v1/datasources/{name}/introspect` — prove the role posture and
    /// read the schema as the effective principal sees it.
    pub async fn introspect(&self, source: &str) -> Result<IntrospectResponse> {
        Self::send(self.req(
            reqwest::Method::POST,
            &format!("/v1/datasources/{source}/introspect"),
        ))
        .await
    }

    /// Seed a contract from the schema the effective principal can see.
    pub async fn introspect_contract_draft(&self, source: &str) -> Result<IntrospectResponse> {
        Self::send(
            self.req(
                reqwest::Method::POST,
                &format!("/v1/datasources/{source}/introspect"),
            )
            .query(&[("draft", "contract")]),
        )
        .await
    }

    /// `POST /v1/datasources/{name}/planner/ask` — ask a conversational
    /// planner a question.
    ///
    /// It executes nothing. `admitted_sql` is what the allowlist let through,
    /// for the caller to run through a contract; `plan_pinned` is false
    /// everywhere today, and the response says in words what that means.
    pub async fn planner_ask(
        &self,
        source: &str,
        question: &str,
        mode: Option<&str>,
    ) -> Result<PlannerAskResponse> {
        Self::send(
            self.req(
                reqwest::Method::POST,
                &format!("/v1/datasources/{source}/planner/ask"),
            )
            .json(&PlannerAskRequest {
                question: question.to_string(),
                mode: mode.map(str::to_string),
            }),
        )
        .await
    }
}

/// Which asset registry a route segment names.
///
/// A closed enum rather than a `&str`, because the three segments are the
/// service's own vocabulary and a typo in one is a 404 at run time rather than
/// a compile error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetRoute {
    Contracts,
    QueryDocuments,
    MetricViews,
    DataViews,
    DataSources,
    Mappings,
}

impl AssetRoute {
    pub fn segment(self) -> &'static str {
        match self {
            AssetRoute::Contracts => "contracts",
            AssetRoute::QueryDocuments => "query-documents",
            AssetRoute::MetricViews => "metricviews",
            AssetRoute::DataViews => "dataviews",
            AssetRoute::DataSources => "datasources",
            AssetRoute::Mappings => "mappings",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn query_document_helpers_use_control_routes_and_decode_status() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for response in [
                r#"{"asset_ref":"pipeline@1","kind":"QueryDocument","unchanged":false,"findings":[]}"#,
                r#"{"accepted":1,"jobs":["sjb-fixture"],"detail":"queued"}"#,
                r#"{"slices":[{"slice":"2026-09-30","job_id":"sjb-fixture","state":"done","refusal":null,"path":"reports/pipeline/2026-09-30.md","published":true}]}"#,
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut data = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = stream.read(&mut buffer).unwrap();
                    assert!(read > 0);
                    data.extend_from_slice(&buffer[..read]);
                    if let Some(header_end) = data.windows(4).position(|v| v == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&data[..header_end]);
                        let length = header
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if data.len() >= header_end + 4 + length {
                            break;
                        }
                    }
                }
                requests.push(String::from_utf8(data).unwrap());
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
            }
            requests
        });
        let client = MatrixClient::new(&format!("http://{addr}"), None);
        let asset = munarium_matrix_types::parse_asset(include_str!(
            "../../../fixtures/assets/valid/query-document.yaml"
        ))
        .unwrap();
        let munarium_matrix_types::Asset::QueryDocument(document) = asset else {
            panic!("expected document")
        };
        assert_eq!(
            client.apply_query_document(&document).await.unwrap().kind,
            "QueryDocument"
        );
        assert_eq!(
            client
                .run_query_document("pipeline", "2026-09-30")
                .await
                .unwrap()
                .jobs,
            ["sjb-fixture"]
        );
        assert!(
            client
                .query_document_slices("pipeline")
                .await
                .unwrap()
                .slices[0]
                .published
        );
        assert!(client
            .run_query_document("../wrong", "2026-09-30")
            .await
            .is_err());
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("POST /v1/assets "));
        assert!(requests[0].contains("\"kind\":\"QueryDocument\""));
        assert!(requests[1].starts_with("POST /v1/query-documents/pipeline/runs "));
        assert!(requests[1].contains("2026-09-30"));
        assert!(requests[2].starts_with("GET /v1/query-documents/pipeline/slices "));
    }

    /// Serve `responses` in order on a loopback port, one connection each,
    /// and return the request lines received.
    fn stub(responses: Vec<&'static str>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut lines = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut data = Vec::new();
                let mut buffer = [0u8; 4096];
                while !data.windows(4).any(|v| v == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    assert!(read > 0);
                    data.extend_from_slice(&buffer[..read]);
                }
                let text = String::from_utf8(data).unwrap();
                lines.push(text.lines().next().unwrap_or_default().to_string());
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
            }
            lines
        });
        (format!("http://{addr}"), server)
    }

    #[tokio::test]
    async fn journal_calls_encode_filters_and_decode_the_next_cursor() {
        let (url, server) = stub(vec![
            r#"{"entries":[],"next_before":"next.page"}"#,
            r#"{"entries":[]}"#,
        ]);
        let c = MatrixClient::new(&url, Some("t"));
        let page = c
            .journal_page(&JournalFilter {
                kind: Some("verify"),
                source: Some("crm"),
                refusals: Some(true),
                from: Some("2026-12-07T00:00:00+01:00"),
                to: Some("2026-12-07T00:00:00Z"),
                asset: Some("crm@1"),
                request_id: Some("request&exact=1"),
                cursor: Some("last.page"),
                limit: Some(1),
            })
            .await
            .unwrap();
        assert_eq!(page.next_before.as_deref(), Some("next.page"));
        assert!(c.journal(20).await.unwrap().next_before.is_none());
        assert_eq!(
            server.join().unwrap(),
            [
                "GET /v1/journal?limit=1&kind=verify&source=crm&refusals=true&from=2026-12-07T00%3A00%3A00%2B01%3A00&to=2026-12-07T00%3A00%3A00Z&asset=crm%401&request_id=request%26exact%3D1&cursor=last.page HTTP/1.1",
                "GET /v1/journal?limit=20 HTTP/1.1",
            ]
        );
    }

    #[tokio::test]
    async fn management_reads_call_their_routes_and_decode() {
        let (url, server) = stub(vec![
            r#"{"queues":[{"queue":"sync","state":"queued","count":2,"oldest_age_seconds":40}]}"#,
            r#"{"hours":6,"kinds":[{"kind":"execute","total":3,"refused":1}]}"#,
            r#"{"hours":24,"refusals":[]}"#,
            r#"{"sources":[]}"#,
            r#"{"runs":[]}"#,
            r#"{"checkpoints":[]}"#,
            r#"{"verifications":[]}"#,
            r#"{"assets":[{"asset_ref":"crm@1","request_id":"d-1","applied_at":"2026-12-07"}]}"#,
            r#"{"jobs":[{"id":"sjb-1","queue":"sync","kind":"document","target":"share@2","entity":"","state":"failed","attempts":1,"error_code":"policy_denied","created_at":"t","updated_at":"t","scheduled_at":"t","age_seconds":5}],"next_cursor":"5.sjb-1"}"#,
            r#"{"id":"sjb-1","queue":"sync","kind":"sync","target":"crm","entity":"accounts","state":"queued","attempts":0,"created_at":"t","updated_at":"t","scheduled_at":"t","age_seconds":1}"#,
            r#"{"settings":[{"name":"DATABASE_URL","value":"present","source":"environment","class":"secret"}],"secret_references":[],"ambient_credentials":[],"warnings":[]}"#,
        ]);
        let c = MatrixClient::new(&url, Some("t"));
        assert_eq!(c.report_queues().await.unwrap().queues[0].count, 2);
        assert_eq!(
            c.report_activity(Some(6)).await.unwrap().kinds[0].refused,
            1
        );
        assert!(c.report_refusals(None).await.unwrap().refusals.is_empty());
        assert!(c.report_budgets().await.unwrap().sources.is_empty());
        assert!(c
            .report_sync_runs(Some("crm"), Some(10))
            .await
            .unwrap()
            .runs
            .is_empty());
        assert!(c
            .report_checkpoints(Some("crm"))
            .await
            .unwrap()
            .checkpoints
            .is_empty());
        assert!(c
            .report_verifications()
            .await
            .unwrap()
            .verifications
            .is_empty());
        assert_eq!(
            c.report_drift().await.unwrap().assets[0]
                .request_id
                .as_deref(),
            Some("d-1")
        );
        let page = c
            .jobs(&JobFilter {
                kind: Some("document"),
                state: Some("failed"),
                cursor: Some("9.sjb-0"),
                limit: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(page.jobs[0].error_code.as_deref(), Some("policy_denied"));
        assert_eq!(page.next_cursor.as_deref(), Some("5.sjb-1"));
        assert_eq!(c.job("sjb-1").await.unwrap().entity, "accounts");
        assert!(c.job("../x").await.is_err());
        assert_eq!(
            c.config_effective().await.unwrap().settings[0]
                .value
                .as_deref(),
            Some("present")
        );
        assert_eq!(
            server.join().unwrap(),
            [
                "GET /v1/reports/queues HTTP/1.1",
                "GET /v1/reports/activity?hours=6 HTTP/1.1",
                "GET /v1/reports/refusals HTTP/1.1",
                "GET /v1/reports/budgets HTTP/1.1",
                "GET /v1/reports/sync-runs?source=crm&limit=10 HTTP/1.1",
                "GET /v1/reports/checkpoints?source=crm HTTP/1.1",
                "GET /v1/reports/verifications HTTP/1.1",
                "GET /v1/reports/drift HTTP/1.1",
                "GET /v1/jobs?kind=document&state=failed&cursor=9.sjb-0&limit=1 HTTP/1.1",
                "GET /v1/jobs/sjb-1 HTTP/1.1",
                "GET /v1/config/effective HTTP/1.1",
            ]
        );
    }

    /// Every `/v1` route the server mounts is reachable from this client.
    ///
    /// The guard that would have caught the real gap: until 2026-08-30 this
    /// client covered the registry and the operations and NOT the query plane,
    /// so `execute` — the one surface a customer actually calls — was reached
    /// by a hand-rolled `reqwest` call in two places instead. A count is not
    /// enough; this scrapes the server's own router and checks each path has a
    /// method that names it.
    ///
    /// Deliberately crude, and deliberately not a `cargo tree`-style import of
    /// the server crate: ground rule 1 forbids that edge, so the check reads
    /// the file. A path that moves breaks this test, which is the point.
    #[test]
    fn every_served_v1_route_is_reachable_from_this_client() {
        let router = [
            include_str!("../../munarium-matrix-server/src/rest.rs"),
            include_str!("../../munarium-matrix-server/src/management.rs"),
        ]
        .concat();
        let me = include_str!("lib.rs");

        let mut missing: Vec<String> = Vec::new();
        let mut seen = 0usize;
        for line in router.lines() {
            let line = line.trim();
            let Some(rest) = line.strip_prefix(".route(\"/v1/") else {
                continue;
            };
            let Some(end) = rest.find('"') else { continue };
            let path = &rest[..end];
            seen += 1;
            // The tail after the last `{...}` placeholder is what a client
            // method's format string ends with: `promotion`, `execute`,
            // `gate-history`, or the bare collection name.
            let tail = path.rsplit('/').next().unwrap_or(path);
            let needle = if tail.starts_with('{') {
                // `/v1/contracts/{name}` — covered by `get_yaml`, which takes
                // the collection as an argument.
                path.split('/').next().unwrap_or(path).to_string()
            } else {
                tail.to_string()
            };
            if !me.contains(&needle) {
                missing.push(path.to_string());
            }
        }
        // A scrape that finds nothing passes trivially, which is the failure
        // mode of every check like this. The floor is the guard on the guard.
        assert!(
            seen > 20,
            "the route scrape found only {seen} /v1 routes — it has drifted from rest.rs"
        );
        assert!(
            missing.is_empty(),
            "served /v1 routes this client cannot reach: {missing:?}"
        );
    }

    #[test]
    fn every_asset_route_segment_matches_the_service() {
        // The segments the server mounts. A typo here is a 404 at run time,
        // which is why they are an enum and why this test exists.
        assert_eq!(AssetRoute::Contracts.segment(), "contracts");
        assert_eq!(AssetRoute::QueryDocuments.segment(), "query-documents");
        assert_eq!(AssetRoute::MetricViews.segment(), "metricviews");
        assert_eq!(AssetRoute::DataViews.segment(), "dataviews");
        assert_eq!(AssetRoute::DataSources.segment(), "datasources");
        assert_eq!(AssetRoute::Mappings.segment(), "mappings");
    }

    #[test]
    fn debug_never_prints_the_token() {
        let c = MatrixClient::new("http://x", Some("secret-token-value"));
        let s = format!("{c:?}");
        assert!(!s.contains("secret-token-value"), "{s}");
    }

    fn problem(status: u16, code: Option<&str>, detail: &str) -> ClientError {
        let mut p = Problem::new("x", status, "t", detail);
        if let Some(c) = code {
            p.refusal = Some(serde_json::json!({ "class": "not_covered", "code": c }));
        }
        ClientError::Problem(Box::new(p))
    }

    #[test]
    fn a_missing_metric_view_is_the_422_the_runtime_actually_produces() {
        // The bug this pins: `to_string().contains("404")` matched nothing
        // that happens, so the data-view fallback was unreachable and
        // `verify_view` on a native data view reported the metric view's
        // absence instead of verifying it.
        assert!(no_such_view(&problem(
            422,
            Some("not_covered"),
            "no MetricView named 'pipeline-by-region' is registered"
        )));
        assert!(no_such_view(&problem(404, None, "not found")));
    }

    #[test]
    fn a_changed_definition_is_not_retried_as_a_data_view() {
        // A real answer about a view that EXISTS. Retrying it as something
        // else replaces a precise refusal with a wrong one.
        assert!(!no_such_view(&problem(
            422,
            Some("metric_view_changed"),
            "the definition moved since it was verified"
        )));
        assert!(!no_such_view(&problem(
            403,
            Some("policy_denied"),
            "denied"
        )));
        assert!(!no_such_view(&ClientError::Transport("refused".into())));
    }
}
